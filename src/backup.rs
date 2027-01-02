//! Encrypted backup bundle (admin "Download a backup" and `ebp backup ...`).
//!
//! What a bundle holds:
//! * `ebp.sqlite3` — a consistent snapshot of the EBP database (invoices,
//!   stores, payment history, settings). Signed-in admin sessions are
//!   removed from the copy. Secrets inside it (webhook secrets, API keys)
//!   stay encrypted with the server's key-encryption key.
//! * `ebp.key` — included ONLY when the server manages its own `ebp.key`
//!   file (the default), so ONE file restores everything (the bundle is
//!   itself locked with the admin password, and it already holds the wallet
//!   folder, which matters more). When `EBP_KEY_ENCRYPTION_KEY` is supplied
//!   via the environment, `ebp.key` is omitted so the database snapshot
//!   stays protected by the separately managed environment key.
//! * `barkd/...` — the wallet's data folder, ONLY in managed-barkd mode
//!   (when EBP runs barkd itself). With a separate barkd container EBP
//!   cannot see those files; the bundle says so.
//!
//! The recovery words remain the real backup of the money. This bundle is
//! for speed and history.
//!
//! Format (everything after the header is one ChaCha20-Poly1305 message):
//! `EBPBAK1\n` | iterations u32 BE | salt 16 | nonce 12 | ciphertext+tag.
//! The 40-byte header is authenticated as associated data. The key is
//! PBKDF2-HMAC-SHA256(backup password, salt, iterations). The backup
//! password is chosen at download time and is never stored.
//! Plaintext: count u32 BE, then per entry: name_len u16 BE, name,
//! data_len u64 BE, data.

use std::path::{Path, PathBuf};

use zeroize::Zeroize;

use crate::error::AppError;

const MAGIC: &[u8; 8] = b"EBPBAK1\n";
const HEADER_LEN: usize = 8 + 4 + 16 + 12;
pub const DEFAULT_ITERATIONS: u32 = 600_000;
const MIN_ITERATIONS: u32 = 1_000;
const MAX_ITERATIONS: u32 = 5_000_000;
pub const MIN_PASSWORD_LEN: usize = 16;
pub const MAX_PASSWORD_LEN: usize = 200;
/// Refuse to build or open anything bigger than this (the bundle is held in
/// memory; a wallet database is megabytes at most).
pub const MAX_TOTAL_BYTES: usize = 256 * 1024 * 1024;
pub const MAX_ENTRIES: usize = 10_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub data: Vec<u8>,
}

impl Drop for Entry {
    fn drop(&mut self) {
        self.data.zeroize();
    }
}

/// RAII guard that zeroizes an in-place decrypted plaintext slice on drop,
/// including early error returns and unwinds.
struct ZeroizeOnDrop<'a>(&'a mut [u8]);

impl Drop for ZeroizeOnDrop<'_> {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

/// Open a regular file without following symlinks on Unix, returning the open
/// handle and its size from `fstat` (`File::metadata`) so callers read from the
/// exact file they sized.
fn open_regular_file_nofollow(path: &Path) -> Result<(std::fs::File, usize), AppError> {
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "x86", target_arch = "riscv64")
    ))]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // Linux asm-generic/fcntl.h: O_NOFOLLOW = 0o400000 (0x20000).
        opts.custom_flags(0o400000);
    }
    #[cfg(all(target_os = "linux", any(target_arch = "aarch64", target_arch = "arm")))]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // Linux arch/{arm64,arm}/include/uapi/asm/fcntl.h: O_NOFOLLOW = 0o100000 (0x8000).
        opts.custom_flags(0o100000);
    }
    #[cfg(any(
        target_os = "macos",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd"
    ))]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // BSD / macOS sys/fcntl.h: O_NOFOLLOW = 0x0100.
        opts.custom_flags(0x0100);
    }
    let file = opts
        .open(path)
        .map_err(|e| AppError::Internal(format!("backup read failed: {e}")))?;
    let meta = file
        .metadata()
        .map_err(|e| AppError::Internal(format!("backup read failed: {e}")))?;
    if !meta.is_file() {
        return Err(AppError::Internal(
            "backup read failed: snapshot is not a regular file".into(),
        ));
    }
    let len = usize::try_from(meta.len()).map_err(|_| {
        AppError::BadRequest(
            "the data is too large to back up this way; snapshot the whole server volume instead"
                .into(),
        )
    })?;
    Ok((file, len))
}

/// RAII private (`0700`) scratch directory for temporary unencrypted SQLite
/// snapshots; deleted automatically on drop (including early error or panic).
pub(crate) struct ScratchDir(PathBuf);

impl ScratchDir {
    fn new_in(parent: &Path) -> Result<Self, AppError> {
        let dir = parent.join(format!(".ebp-backup-{}", crate::util::random_hex(8)));
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder
            .create(&dir)
            .map_err(|e| AppError::Internal(format!("backup scratch dir failed: {e}")))?;
        Ok(Self(dir))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Temporary raw snapshot of the EBP database created inside the live SQLite
/// mutex so the mutex can be released immediately before scrubbing, re-vacuuming,
/// and reading bytes on a blocking thread.
pub struct RawDbSnapshot {
    scratch: ScratchDir,
    raw_path: PathBuf,
}

pub fn validate_password(p: &str) -> Result<(), AppError> {
    let n = p.chars().count();
    if n < MIN_PASSWORD_LEN {
        return Err(AppError::BadRequest(format!(
            "choose a backup password of at least {MIN_PASSWORD_LEN} characters (a few random words works well)"
        )));
    }
    if n > MAX_PASSWORD_LEN {
        return Err(AppError::BadRequest(
            "that backup password is too long".into(),
        ));
    }
    crate::weak_password::check(p)
}

/// Entry names are relative, plain and short: no `..`, no absolute paths.
pub fn valid_name(name: &str) -> bool {
    if name.is_empty() || name.len() > 200 || name.starts_with('/') {
        return false;
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '/'))
    {
        return false;
    }
    name.split('/')
        .all(|c| !c.is_empty() && c != "." && c != "..")
}

fn encoded_len_from_sizes<'a>(
    count: usize,
    items: impl Iterator<Item = (&'a str, usize)>,
) -> Result<usize, AppError> {
    if count > MAX_ENTRIES {
        return Err(AppError::BadRequest(
            "the data is too large to back up this way; snapshot the whole server volume instead"
                .into(),
        ));
    }
    let mut total_data = 0usize;
    let mut plain_len = 4usize;
    for (name, data_len) in items {
        total_data = total_data.saturating_add(data_len);
        if total_data > MAX_TOTAL_BYTES {
            return Err(AppError::BadRequest(
                "the data is too large to back up this way; snapshot the whole server volume instead"
                    .into(),
            ));
        }
        let name_len = u16::try_from(name.len())
            .map_err(|_| AppError::BadRequest("a file name in the backup is too long".into()))?;
        plain_len = plain_len
            .checked_add(2 + usize::from(name_len) + 8)
            .and_then(|n| n.checked_add(data_len))
            .ok_or_else(|| {
                AppError::BadRequest(
                    "the data is too large to back up this way; snapshot the whole server volume instead"
                        .into(),
                )
            })?;
    }
    Ok(plain_len)
}

fn write_entries_into(entries: &[Entry], out: &mut Vec<u8>) {
    out.extend_from_slice(&(entries.len() as u32).to_be_bytes());
    for e in entries {
        out.extend_from_slice(&(e.name.len() as u16).to_be_bytes());
        out.extend_from_slice(e.name.as_bytes());
        out.extend_from_slice(&(e.data.len() as u64).to_be_bytes());
        out.extend_from_slice(&e.data);
    }
}

#[cfg(test)]
fn encode(entries: &[Entry]) -> Result<Vec<u8>, AppError> {
    let plain_len = encoded_len_from_sizes(
        entries.len(),
        entries.iter().map(|e| (e.name.as_str(), e.data.len())),
    )?;
    let mut out = Vec::with_capacity(plain_len);
    write_entries_into(entries, &mut out);
    Ok(out)
}

fn take<'a>(buf: &mut &'a [u8], n: usize) -> Result<&'a [u8], AppError> {
    if buf.len() < n {
        return Err(corrupt());
    }
    let (a, b) = buf.split_at(n);
    *buf = b;
    Ok(a)
}

fn corrupt() -> AppError {
    AppError::BadRequest("this backup file is damaged or incomplete".into())
}

fn decode_refs(mut buf: &[u8]) -> Result<Vec<(&str, &[u8])>, AppError> {
    let count = u32::from_be_bytes(take(&mut buf, 4)?.try_into().unwrap()) as usize;
    if count > MAX_ENTRIES {
        return Err(corrupt());
    }
    let mut out = Vec::with_capacity(count.min(buf.len() / 10));
    for _ in 0..count {
        let nl = u16::from_be_bytes(take(&mut buf, 2)?.try_into().unwrap()) as usize;
        let name = std::str::from_utf8(take(&mut buf, nl)?).map_err(|_| corrupt())?;
        if !valid_name(name) {
            return Err(AppError::BadRequest(
                "this backup contains an unsafe file name and was not opened".into(),
            ));
        }
        let dl = u64::from_be_bytes(take(&mut buf, 8)?.try_into().unwrap());
        let dl = usize::try_from(dl).map_err(|_| corrupt())?;
        let data = take(&mut buf, dl)?;
        out.push((name, data));
    }
    if !buf.is_empty() {
        return Err(corrupt());
    }
    Ok(out)
}

fn decode(buf: &[u8]) -> Result<Vec<Entry>, AppError> {
    let refs = decode_refs(buf)?;
    let mut out = Vec::with_capacity(refs.len());
    for (name, data) in refs {
        out.push(Entry {
            name: name.to_string(),
            data: data.to_vec(),
        });
    }
    Ok(out)
}

/// Decode the decrypted binary entry stream without running key derivation.
/// Exposed for fuzzing the container framing and entry-name safety checks.
pub fn decode_entries(buf: &[u8]) -> Result<Vec<Entry>, AppError> {
    decode(buf)
}

fn derive_key(password: &str, salt: &[u8], iterations: u32) -> [u8; 32] {
    crate::admin_auth::pbkdf2(password.as_bytes(), salt, iterations)
}

/// Encrypt `entries` under `password` (slow: PBKDF2; run on a blocking thread).
pub fn seal(entries: &[Entry], password: &str) -> Result<Vec<u8>, AppError> {
    seal_with(entries, password, DEFAULT_ITERATIONS)
}

pub fn seal_with(entries: &[Entry], password: &str, iterations: u32) -> Result<Vec<u8>, AppError> {
    let mut salt = [0u8; 16];
    let mut nonce = [0u8; 12];
    crate::util::fill_random(&mut salt);
    crate::util::fill_random(&mut nonce);
    seal_with_params(entries, password, iterations, salt, nonce)
}

fn seal_with_params(
    entries: &[Entry],
    password: &str,
    iterations: u32,
    salt: [u8; 16],
    nonce: [u8; 12],
) -> Result<Vec<u8>, AppError> {
    let plain_len = encoded_len_from_sizes(
        entries.len(),
        entries.iter().map(|e| (e.name.as_str(), e.data.len())),
    )?;
    let mut out = Vec::with_capacity(HEADER_LEN + plain_len + crate::aead::TAG_LEN);
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&iterations.to_be_bytes());
    out.extend_from_slice(&salt);
    out.extend_from_slice(&nonce);
    write_entries_into(entries, &mut out);
    let key = zeroize::Zeroizing::new(derive_key(password, &salt, iterations));
    crate::aead::seal_in_place_after_prefix(&key, &nonce, HEADER_LEN, &mut out);
    Ok(out)
}

/// Backing storage for a backup item so large on-disk SQLite snapshots can be
/// streamed directly into the single in-place AEAD output buffer (~1x peak RAM)
/// instead of being copied into memory multiple times.
pub(crate) enum BackupSource {
    Bytes(Vec<u8>),
    File {
        file: std::fs::File,
        len: usize,
        _scratch: Option<ScratchDir>,
    },
}

impl Drop for BackupSource {
    fn drop(&mut self) {
        if let BackupSource::Bytes(data) = self {
            data.zeroize();
        }
    }
}

pub(crate) struct BackupItem {
    pub name: String,
    pub source: BackupSource,
}

impl BackupItem {
    pub fn from_entry(mut entry: Entry) -> Self {
        let data = std::mem::take(&mut entry.data);
        let name = std::mem::take(&mut entry.name);
        Self {
            name,
            source: BackupSource::Bytes(data),
        }
    }

    pub fn from_scrubbed_db(snap: ScrubbedDbSnapshot) -> Result<Self, AppError> {
        let (file, len) = open_regular_file_nofollow(&snap.path)?;
        Ok(Self {
            name: "ebp.sqlite3".into(),
            source: BackupSource::File {
                file,
                len,
                _scratch: Some(snap._scratch),
            },
        })
    }

    fn data_len(&self) -> usize {
        match &self.source {
            BackupSource::Bytes(b) => b.len(),
            BackupSource::File { len, .. } => *len,
        }
    }

    fn into_entry(mut self) -> Result<Entry, AppError> {
        let data = match &mut self.source {
            BackupSource::Bytes(b) => std::mem::take(b),
            BackupSource::File { file, len, .. } => {
                let mut buf = vec![0u8; *len];
                std::io::Read::read_exact(file, &mut buf)
                    .map_err(|e| AppError::Internal(format!("backup read failed: {e}")))?;
                let mut extra = [0u8; 1];
                let n = std::io::Read::read(file, &mut extra)
                    .map_err(|e| AppError::Internal(format!("backup read failed: {e}")))?;
                if n != 0 {
                    buf.zeroize();
                    return Err(AppError::Internal(
                        "backup read failed: snapshot grew while reading".into(),
                    ));
                }
                buf
            }
        };
        let name = std::mem::take(&mut self.name);
        Ok(Entry { name, data })
    }
}

/// Stream disk- and memory-backed items into one pre-sized buffer and encrypt
/// in place with `ring`'s ChaCha20-Poly1305 (exact same wire format as [`seal`]).
pub(crate) fn seal_items(items: Vec<BackupItem>, password: &str) -> Result<Vec<u8>, AppError> {
    seal_items_with(items, password, DEFAULT_ITERATIONS)
}

pub(crate) fn seal_items_with(
    items: Vec<BackupItem>,
    password: &str,
    iterations: u32,
) -> Result<Vec<u8>, AppError> {
    let mut salt = [0u8; 16];
    let mut nonce = [0u8; 12];
    crate::util::fill_random(&mut salt);
    crate::util::fill_random(&mut nonce);
    seal_items_with_params(items, password, iterations, salt, nonce)
}

fn seal_items_with_params(
    items: Vec<BackupItem>,
    password: &str,
    iterations: u32,
    salt: [u8; 16],
    nonce: [u8; 12],
) -> Result<Vec<u8>, AppError> {
    let plain_len = encoded_len_from_sizes(
        items.len(),
        items.iter().map(|i| (i.name.as_str(), i.data_len())),
    )?;
    let mut out = Vec::with_capacity(HEADER_LEN + plain_len + crate::aead::TAG_LEN);
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&iterations.to_be_bytes());
    out.extend_from_slice(&salt);
    out.extend_from_slice(&nonce);
    out.extend_from_slice(&(items.len() as u32).to_be_bytes());
    let write_res: Result<(), AppError> = (|| {
        for mut item in items {
            let data_len = item.data_len();
            out.extend_from_slice(&(item.name.len() as u16).to_be_bytes());
            out.extend_from_slice(item.name.as_bytes());
            out.extend_from_slice(&(data_len as u64).to_be_bytes());
            match &mut item.source {
                BackupSource::Bytes(data) => out.extend_from_slice(data),
                BackupSource::File { file, len, .. } => {
                    let start = out.len();
                    out.resize(start + *len, 0);
                    std::io::Read::read_exact(file, &mut out[start..start + *len])
                        .map_err(|e| AppError::Internal(format!("backup read failed: {e}")))?;
                    let mut extra = [0u8; 1];
                    let n = std::io::Read::read(file, &mut extra)
                        .map_err(|e| AppError::Internal(format!("backup read failed: {e}")))?;
                    if n != 0 {
                        return Err(AppError::Internal(
                            "backup read failed: snapshot grew while reading".into(),
                        ));
                    }
                }
            }
            // `item` drops immediately here, releasing its buffer or scratch dir.
        }
        Ok(())
    })();
    if let Err(err) = write_res {
        out.zeroize();
        return Err(err);
    }
    let key = zeroize::Zeroizing::new(derive_key(password, &salt, iterations));
    crate::aead::seal_in_place_after_prefix(&key, &nonce, HEADER_LEN, &mut out);
    Ok(out)
}

/// Decrypt and parse a bundle. A wrong password and a damaged file look the
/// same on purpose (the cipher cannot tell them apart).
pub fn open(bytes: &[u8], password: &str) -> Result<Vec<Entry>, AppError> {
    let plain = zeroize::Zeroizing::new(decrypt(bytes, password)?);
    decode(&plain)
}

/// Decrypt a bundle in place (avoiding a full ciphertext copy) and parse its entries.
pub fn open_in_place(bytes: &mut [u8], password: &str) -> Result<Vec<Entry>, AppError> {
    let plain = ZeroizeOnDrop(decrypt_in_place(bytes, password)?);
    decode(plain.0)
}

struct BackupHeader {
    header: [u8; HEADER_LEN],
    nonce: [u8; 12],
    key: zeroize::Zeroizing<[u8; 32]>,
}

/// Validate the 40-byte backup header and derive the AEAD key from `password`.
fn parse_and_derive_key(bytes: &[u8], password: &str) -> Result<BackupHeader, AppError> {
    if bytes.len() < HEADER_LEN + crate::aead::TAG_LEN || &bytes[..8] != MAGIC {
        return Err(AppError::BadRequest(
            "this is not an Easy Bitcoin Payments backup file".into(),
        ));
    }
    let iterations = u32::from_be_bytes(bytes[8..12].try_into().unwrap());
    if !(MIN_ITERATIONS..=MAX_ITERATIONS).contains(&iterations) {
        return Err(corrupt());
    }
    let mut header = [0u8; HEADER_LEN];
    header.copy_from_slice(&bytes[..HEADER_LEN]);
    let salt = &header[12..28];
    let nonce: [u8; 12] = header[28..40].try_into().map_err(|_| corrupt())?;
    let key = zeroize::Zeroizing::new(derive_key(password, salt, iterations));
    Ok(BackupHeader { header, nonce, key })
}

fn decrypt_failed() -> AppError {
    AppError::BadRequest(
        "could not open the backup: wrong backup password, or the file is damaged".into(),
    )
}

/// Check the header and decrypt in place; returns the plaintext subslice.
fn decrypt_in_place<'a>(bytes: &'a mut [u8], password: &str) -> Result<&'a mut [u8], AppError> {
    let hdr = parse_and_derive_key(bytes, password)?;
    crate::aead::open_in_place(&hdr.key, &hdr.nonce, &hdr.header, &mut bytes[HEADER_LEN..])
        .ok_or_else(decrypt_failed)
}

/// Check the header and decrypt; the plaintext is the encoded entry list.
fn decrypt(bytes: &[u8], password: &str) -> Result<Vec<u8>, AppError> {
    let hdr = parse_and_derive_key(bytes, password)?;
    crate::aead::open(&hdr.key, &hdr.nonce, &hdr.header, &bytes[HEADER_LEN..])
        .ok_or_else(decrypt_failed)
}

fn inspect_plain(buf: &[u8]) -> Result<Vec<(String, usize)>, AppError> {
    let refs = decode_refs(buf)?;
    Ok(refs
        .into_iter()
        .map(|(name, data)| (name.to_string(), data.len()))
        .collect())
}

/// Open a bundle and list what it holds (names and sizes) without copying
/// the files out: for the admin page's "Check a backup".
pub fn inspect(bytes: &[u8], password: &str) -> Result<Vec<(String, usize)>, AppError> {
    let plain = zeroize::Zeroizing::new(decrypt(bytes, password)?);
    inspect_plain(&plain)
}

/// Like [`inspect`], decrypting `bytes` in place so checking a large backup
/// allocates zero extra ciphertext/plaintext buffers.
pub fn inspect_in_place(
    bytes: &mut [u8],
    password: &str,
) -> Result<Vec<(String, usize)>, AppError> {
    let plain = ZeroizeOnDrop(decrypt_in_place(bytes, password)?);
    inspect_plain(plain.0)
}

/// Files a restore does not need: lock files (they belong to a running
/// process) and the daemon's debug log.
fn is_not_worth_backing_up(name: &str) -> bool {
    matches!(name, "LOCK" | "barkd.lock" | "debug.log")
}

fn is_sqlite_name(n: &str) -> bool {
    let n = n.to_ascii_lowercase();
    n.ends_with(".sqlite") || n.ends_with(".sqlite3") || n.ends_with(".db")
}

fn is_sqlite_sidecar(n: &str) -> bool {
    let n = n.to_ascii_lowercase();
    n.ends_with("-wal") || n.ends_with("-shm") || n.ends_with("-journal")
}

/// Consistent copy of a SQLite file (`VACUUM INTO` reads a snapshot inside a
/// private `0700` scratch directory so unencrypted wallet bytes are never
/// created with world-readable permissions and are always removed on drop).
fn sqlite_snapshot_to_file(
    src: &Path,
    tmp_dir: &Path,
) -> Result<(ScratchDir, std::fs::File, usize), AppError> {
    let scratch = ScratchDir::new_in(tmp_dir)?;
    let tmp = scratch.path().join("snapshot.sqlite3");
    let conn = rusqlite::Connection::open_with_flags(
        src,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    conn.execute_batch(
        "PRAGMA busy_timeout = 5000;
         PRAGMA cache_size = -4000;
         PRAGMA mmap_size = 0;",
    )?;
    conn.execute("VACUUM INTO ?1", [tmp.to_string_lossy().as_ref()])?;
    let (file, len) = open_regular_file_nofollow(&tmp)?;
    Ok((scratch, file, len))
}

/// Scrubbed database snapshot kept on disk in its private `0700` scratch dir
/// until streamed directly into the encrypted bundle.
pub struct ScrubbedDbSnapshot {
    _scratch: ScratchDir,
    path: PathBuf,
    scrubbed_vacuum_ran: bool,
}

impl ScrubbedDbSnapshot {
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn scrubbed_vacuum_ran(&self) -> bool {
        self.scrubbed_vacuum_ran
    }
}

/// Take only the initial consistent `VACUUM INTO` snapshot while holding the
/// live SQLite mutex. Call [`scrub_database_snapshot`] afterward outside the
/// mutex (on a blocking thread) to strip secrets and re-vacuum free pages.
pub fn snapshot_raw_database(conn: &rusqlite::Connection) -> Result<RawDbSnapshot, AppError> {
    let dir: PathBuf = conn
        .path()
        .map(Path::new)
        .filter(|p| !p.as_os_str().is_empty() && p.as_os_str() != ":memory:")
        .and_then(|p| p.parent())
        .map(|p| {
            if p.as_os_str().is_empty() {
                PathBuf::from(".")
            } else {
                p.to_path_buf()
            }
        })
        .filter(|p| p.is_dir())
        .unwrap_or_else(std::env::temp_dir);
    let scratch = ScratchDir::new_in(&dir)?;
    let raw_path = scratch.path().join("raw.sqlite3");
    conn.execute("VACUUM INTO ?1", [raw_path.to_string_lossy().as_ref()])?;
    Ok(RawDbSnapshot { scratch, raw_path })
}

/// Take a consistent `VACUUM INTO` snapshot using a separate read-only WAL
/// connection so the live SQLite mutex is never blocked during backup.
pub fn snapshot_raw_database_from_path(src: &Path) -> Result<RawDbSnapshot, AppError> {
    let dir: PathBuf = src
        .parent()
        .map(|p| {
            if p.as_os_str().is_empty() {
                PathBuf::from(".")
            } else {
                p.to_path_buf()
            }
        })
        .filter(|p| p.is_dir())
        .unwrap_or_else(std::env::temp_dir);
    let scratch = ScratchDir::new_in(&dir)?;
    let raw_path = scratch.path().join("raw.sqlite3");
    let conn = rusqlite::Connection::open_with_flags(
        src,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    conn.execute_batch(
        "PRAGMA busy_timeout = 5000;
         PRAGMA cache_size = -4000;
         PRAGMA mmap_size = 0;",
    )?;
    conn.execute("VACUUM INTO ?1", [raw_path.to_string_lossy().as_ref()])?;
    Ok(RawDbSnapshot { scratch, raw_path })
}

/// Snapshot the live database off the global SQLite mutex via a separate
/// read-only WAL connection when backed by an on-disk file, falling back
/// gracefully to the main connection for `:memory:` databases (tests) or if
/// read-only opening fails.
pub async fn snapshot_raw_database_for_db(db: &crate::db::Db) -> Result<RawDbSnapshot, AppError> {
    if let Some(path) = db
        .file_path()
        .filter(|p| p.is_file())
        .map(Path::to_path_buf)
    {
        let res = tokio::task::spawn_blocking(move || snapshot_raw_database_from_path(&path))
            .await
            .map_err(|_| AppError::Internal("backup task failed".into()))?;
        match res {
            Ok(snap) => return Ok(snap),
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    "read-only WAL backup snapshot failed; falling back to live connection"
                );
            }
        }
    }
    db.call(|c| snapshot_raw_database(c)).await
}

/// Scrub sessions, 2FA/passkeys, and transient test webhooks from a raw
/// snapshot, re-vacuuming into a clean file only when at least one row was
/// actually deleted (since `raw.sqlite3` was just created by `VACUUM INTO` and
/// already has zero free pages), and keep the scrubbed file on disk so callers
/// can stream it directly into the AEAD buffer.
pub fn scrub_database_snapshot_to_file(
    snap: RawDbSnapshot,
) -> Result<ScrubbedDbSnapshot, AppError> {
    let clean = snap.scratch.path().join("clean.sqlite3");
    let deleted = {
        let copy = rusqlite::Connection::open(&snap.raw_path)?;
        // Overwrite deleted cells immediately AND re-vacuum into a brand-new
        // snapshot whenever any sensitive row was deleted so deleted
        // 2FA/passkey/session bytes cannot linger in SQLite free pages
        // alongside `ebp.key` in the backup bundle. The scratch copy is
        // disposable, so disable temp fsync/rollback-journal overhead.
        copy.execute_batch(
            "PRAGMA secure_delete = ON;
             PRAGMA synchronous = OFF;
             PRAGMA journal_mode = MEMORY;
             PRAGMA cache_size = -4000;
             PRAGMA mmap_size = 0;",
        )?;
        let mut deleted = 0usize;
        // A restored copy must not carry live logins.
        deleted += copy.execute("DELETE FROM admin_sessions", [])?;
        // Two-step sign-in stays out of backups: the file also holds the
        // key that unlocks its secret, and the password alone opens the
        // file, so keeping it would let the password undo the second step.
        // A restored server starts with two-step sign-in off and offers
        // to turn it on again.
        deleted += copy.execute("DELETE FROM admin_totp", [])?;
        deleted += copy.execute("DELETE FROM admin_recovery_codes", [])?;
        // Passkeys are the same kind of second step, and are tied to this
        // server's web address, which a restored server may not share.
        deleted += copy.execute("DELETE FROM admin_passkeys", [])?;
        let has_table = |name: &str| -> Result<bool, rusqlite::Error> {
            let n: i64 = copy.query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
                [name],
                |r| r.get(0),
            )?;
            Ok(n > 0)
        };
        if has_table("settings")? {
            deleted += copy.execute("DELETE FROM settings WHERE key = 'passkey_first'", [])?;
        }
        // Never replay transient in-flight test pings if this backup is restored later.
        if has_table("webhook_deliveries")? {
            deleted += copy.execute(
                "DELETE FROM webhook_deliveries WHERE status = 'pending' AND event = 'webhook.test'",
                [],
            )?;
        }
        if deleted > 0 {
            copy.execute("VACUUM INTO ?1", [clean.to_string_lossy().as_ref()])?;
        }
        deleted
    };
    let (path, scrubbed_vacuum_ran) = if deleted > 0 {
        (clean, true)
    } else {
        (snap.raw_path, false)
    };
    Ok(ScrubbedDbSnapshot {
        _scratch: snap.scratch,
        path,
        scrubbed_vacuum_ran,
    })
}

/// Scrub sessions, 2FA/passkeys, and transient test webhooks from a raw
/// snapshot, re-vacuum into a clean file when needed (clearing free pages),
/// and read bytes.
pub fn scrub_database_snapshot(snap: RawDbSnapshot) -> Result<Entry, AppError> {
    let scrubbed = scrub_database_snapshot_to_file(snap)?;
    let data = std::fs::read(&scrubbed.path)
        .map_err(|e| AppError::Internal(format!("backup read failed: {e}")))?;
    Ok(Entry {
        name: "ebp.sqlite3".into(),
        data,
    })
}

/// Snapshot of the EBP database as a bundle entry, with admin sessions
/// removed. `conn` is the live connection (call inside `Db::call`).
pub fn database_entry(conn: &rusqlite::Connection) -> Result<Entry, AppError> {
    scrub_database_snapshot(snapshot_raw_database(conn)?)
}

/// The at-rest encryption key as a bundle entry (hex, same format as the
/// `ebp.key` file the server reads when no environment key is set).
pub fn key_entry() -> Entry {
    Entry {
        name: "ebp.key".into(),
        data: crate::secrets::get().key_hex().into_bytes(),
    }
}

/// The wallet folder as bundle entries (`barkd/<relative path>`). SQLite
/// files are copied as consistent snapshots; other regular files as-is;
/// symlinks and special files are skipped.
pub fn wallet_entries(datadir: &Path) -> Result<Vec<Entry>, AppError> {
    wallet_items(datadir)?
        .into_iter()
        .map(BackupItem::into_entry)
        .collect()
}

/// Like [`wallet_entries`], but keeps snapshotted SQLite files on disk in
/// private scratch directories until [`seal_items`] streams them directly into
/// the single in-place AEAD output buffer.
pub(crate) fn wallet_items(datadir: &Path) -> Result<Vec<BackupItem>, AppError> {
    let mut out = Vec::new();
    let mut total = 0usize;
    // Temporary snapshots go beside (not inside) the wallet folder: it is the
    // EBP data folder, which is private, and barkd never sees the temp file.
    let tmp_dir = datadir
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    walk(datadir, datadir, tmp_dir, &mut out, &mut total, 0)?;
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

fn walk(
    root: &Path,
    dir: &Path,
    tmp_dir: &Path,
    out: &mut Vec<BackupItem>,
    total: &mut usize,
    depth: usize,
) -> Result<(), AppError> {
    if depth > 8 {
        return Ok(());
    }
    let read = std::fs::read_dir(dir)
        .map_err(|e| AppError::Internal(format!("could not read the wallet folder: {e}")))?;
    for item in read {
        let item = item.map_err(|e| AppError::Internal(format!("wallet folder: {e}")))?;
        let ft = item
            .file_type()
            .map_err(|e| AppError::Internal(format!("wallet folder: {e}")))?;
        let path = item.path();
        let fname = item.file_name().to_string_lossy().to_string();
        if ft.is_dir() {
            walk(root, &path, tmp_dir, out, total, depth + 1)?;
            continue;
        }
        if !ft.is_file() || is_sqlite_sidecar(&fname) || is_not_worth_backing_up(&fname) {
            continue;
        }
        let rel = path
            .strip_prefix(root)
            .map_err(|_| AppError::Internal("wallet folder path error".into()))?
            .to_string_lossy()
            .replace('\\', "/");
        let name = format!("barkd/{rel}");
        if !valid_name(&name) {
            return Err(AppError::BadRequest(format!(
                "the wallet folder has a file name the backup cannot store safely: {rel}"
            )));
        }
        let (source, len) = if is_sqlite_name(&fname) {
            let (scratch, file, len) = sqlite_snapshot_to_file(&path, tmp_dir)?;
            (
                BackupSource::File {
                    file,
                    len,
                    _scratch: Some(scratch),
                },
                len,
            )
        } else {
            let data = std::fs::read(&path)
                .map_err(|e| AppError::Internal(format!("could not read {rel}: {e}")))?;
            let len = data.len();
            (BackupSource::Bytes(data), len)
        };
        *total = total.saturating_add(len);
        if *total > MAX_TOTAL_BYTES {
            return Err(AppError::BadRequest(
                "the wallet folder is too large for this backup; snapshot the whole server volume instead"
                    .into(),
            ));
        }
        out.push(BackupItem { name, source });
    }
    Ok(())
}

fn restore_to_refs(entries: &[(&str, &[u8])], dest: &Path) -> Result<(), AppError> {
    if dest.exists() {
        let empty = dest.is_dir()
            && std::fs::read_dir(dest)
                .map(|mut r| r.next().is_none())
                .unwrap_or(false);
        if !empty {
            return Err(AppError::BadRequest(format!(
                "{} already exists and is not empty; restore into a new, empty folder",
                dest.display()
            )));
        }
    }
    let io = |e: std::io::Error| AppError::Internal(format!("restore failed: {e}"));
    crate::db::create_private_dir(dest).map_err(io)?;
    for &(name, data) in entries {
        if !valid_name(name) {
            return Err(AppError::BadRequest("unsafe file name in backup".into()));
        }
        let target = dest.join(name);
        if let Some(parent) = target.parent() {
            crate::db::create_private_dir(parent).map_err(io)?;
        }
        write_private(&target, data).map_err(io)?;
    }
    Ok(())
}

/// Write `entries` into `dest`, which must not exist or be an empty folder.
/// Never overwrites anything. Files are owner-only.
pub fn restore_to(entries: &[Entry], dest: &Path) -> Result<(), AppError> {
    let refs: Vec<(&str, &[u8])> = entries
        .iter()
        .map(|e| (e.name.as_str(), e.data.as_slice()))
        .collect();
    restore_to_refs(&refs, dest)
}

/// Decrypt a backup bundle in place and write its files directly into `dest`
/// without allocating per-entry copies, returning the number of restored files.
pub fn open_and_restore_to_in_place(
    bytes: &mut [u8],
    password: &str,
    dest: &Path,
) -> Result<usize, AppError> {
    let plain = ZeroizeOnDrop(decrypt_in_place(bytes, password)?);
    let refs = decode_refs(plain.0)?;
    let count = refs.len();
    restore_to_refs(&refs, dest)?;
    Ok(count)
}

// ---------------------------------------------------------------------------
// Restoring a backup onto a NEW server (setup wizard)
// ---------------------------------------------------------------------------
//
// The running server holds its database open and has its encryption key in
// memory, so a restore cannot swap them under it. The wizard therefore only
// STAGES the two files (`stage_restore`) and restarts the server; on the next
// start, before anything is opened, `apply_pending_restore` puts them in
// place. Nothing is ever deleted: the new server's own files are moved aside
// into `restore-previous-<time>/`, and the wallet folder inside the backup is
// never used (the money comes from the recovery words).

/// Why the last staged restore was not applied at this start, if it was not,
/// so the setup page can say so instead of waiting forever.
static RESTORE_REFUSED: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// Record why a staged restore was refused (called once, at startup).
pub fn note_restore_refused(why: String) {
    let _ = RESTORE_REFUSED.set(why);
}

/// The reason a staged restore was refused at this start (`None` when none was).
pub fn restore_refused_reason() -> Option<&'static str> {
    RESTORE_REFUSED.get().map(String::as_str)
}

/// Folder beside the database where a staged restore waits for the next start.
pub const PENDING_DIR: &str = "restore-pending";
const READY_MARKER: &str = "ready";
const ENV_KEY_MARKER: &str = "env-key-restore";

/// What a staged backup holds, for the wizard to show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Staged {
    pub orders: i64,
    pub stores: i64,
}

/// The folder the database lives in (and the key file, and the staging folder).
pub fn data_dir_of(database_path: &str) -> PathBuf {
    Path::new(database_path)
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Verify that the server's active encryption key (`crate::secrets::get()`)
/// can decrypt at least one `enc:v1:` secret in each table that holds
/// encrypted secrets in the staged database. Prevents staging a keyless
/// env-key backup onto a server configured with the wrong `EBP_KEY_ENCRYPTION_KEY`.
fn verify_env_key_unlocks_db(conn: &rusqlite::Connection) -> Result<(), AppError> {
    let mismatch = || {
        AppError::BadRequest(
            "This backup does not include an encryption key, and EBP_KEY_ENCRYPTION_KEY on this server could not unlock the secrets inside it. Set EBP_KEY_ENCRYPTION_KEY to the exact key from the server that made the backup and try again.".into(),
        )
    };
    let table_exists = |name: &str| -> bool {
        conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
            [name],
            |r| Ok(r.get::<_, i64>(0)? != 0),
        )
        .unwrap_or(false)
    };
    let box_ = crate::secrets::get();

    if table_exists("stores") {
        let mut stmt = conn
            .prepare("SELECT id, webhook_secret FROM stores WHERE webhook_secret LIKE 'enc:v1:%' LIMIT 1")
            .map_err(|_| mismatch())?;
        let mut rows = stmt.query([]).map_err(|_| mismatch())?;
        if let Some(row) = rows.next().map_err(|_| mismatch())? {
            let id: String = row.get(0).map_err(|_| mismatch())?;
            let enc: String = row.get(1).map_err(|_| mismatch())?;
            box_.decrypt(&enc, &id).map_err(|_| mismatch())?;
        }
    }
    if table_exists("webhook_endpoints") {
        let mut stmt = conn
            .prepare("SELECT id, secret_enc FROM webhook_endpoints WHERE secret_enc LIKE 'enc:v1:%' LIMIT 1")
            .map_err(|_| mismatch())?;
        let mut rows = stmt.query([]).map_err(|_| mismatch())?;
        if let Some(row) = rows.next().map_err(|_| mismatch())? {
            let id: String = row.get(0).map_err(|_| mismatch())?;
            let enc: String = row.get(1).map_err(|_| mismatch())?;
            box_.decrypt(&enc, &format!("webhook_endpoint:{id}"))
                .map_err(|_| mismatch())?;
        }
    }
    if table_exists("admin_totp") {
        if let Ok(enc) = conn.query_row(
            "SELECT secret_enc FROM admin_totp WHERE secret_enc LIKE 'enc:v1:%' LIMIT 1",
            [],
            |r| r.get::<_, String>(0),
        ) {
            box_.decrypt(&enc, "admin_totp").map_err(|_| mismatch())?;
        }
    }
    if table_exists("settings") {
        if let Ok(enc) = conn.query_row(
            "SELECT value FROM settings WHERE key = 'branta_api_key_enc' AND value LIKE 'enc:v1:%' LIMIT 1",
            [],
            |r| r.get::<_, String>(0),
        ) {
            box_.decrypt(&enc, "branta:api_key")
                .map_err(|_| mismatch())?;
        }
    }
    if table_exists("pay_link_waitlist") {
        let mut stmt = conn
            .prepare("SELECT store_id, link_id, contact_enc FROM pay_link_waitlist WHERE contact_enc LIKE 'enc:v1:%' LIMIT 1")
            .map_err(|_| mismatch())?;
        let mut rows = stmt.query([]).map_err(|_| mismatch())?;
        if let Some(row) = rows.next().map_err(|_| mismatch())? {
            let store_id: String = row.get(0).map_err(|_| mismatch())?;
            let link_id: String = row.get(1).map_err(|_| mismatch())?;
            let enc: String = row.get(2).map_err(|_| mismatch())?;
            box_.decrypt(&enc, &format!("waitlist:{store_id}:{link_id}"))
                .map_err(|_| mismatch())?;
        }
    }
    if table_exists("invoice_contacts") {
        let mut stmt = conn
            .prepare("SELECT store_id, invoice_id, contact_enc FROM invoice_contacts WHERE contact_enc LIKE 'enc:v1:%' LIMIT 1")
            .map_err(|_| mismatch())?;
        let mut rows = stmt.query([]).map_err(|_| mismatch())?;
        if let Some(row) = rows.next().map_err(|_| mismatch())? {
            let store_id: String = row.get(0).map_err(|_| mismatch())?;
            let invoice_id: String = row.get(1).map_err(|_| mismatch())?;
            let enc: String = row.get(2).map_err(|_| mismatch())?;
            box_.decrypt(&enc, &format!("invoice_contact:{store_id}:{invoice_id}"))
                .map_err(|_| mismatch())?;
        }
    }
    Ok(())
}

/// Open a database file on disk and verify its integrity, schema version, and
/// core tables. Refuses a file that is damaged, is not an EBP database, or was
/// written by a newer version. When `verify_current_key` is true, also checks
/// that `crate::secrets::get()` unlocks stored `enc:v1:` secrets inside it.
fn check_database_file_inner(path: &Path, verify_current_key: bool) -> Result<Staged, AppError> {
    let not_ours = || {
        AppError::BadRequest(
            "that backup does not hold an Easy Bitcoin Payments database; nothing was changed"
                .into(),
        )
    };
    let conn =
        rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE)
            .map_err(|_| not_ours())?;
    let check: String = conn
        .query_row("PRAGMA integrity_check", [], |r| r.get(0))
        .map_err(|_| not_ours())?;
    if check != "ok" {
        return Err(AppError::BadRequest(
            "the database inside that backup is damaged; nothing was changed".into(),
        ));
    }
    let version: i64 = conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .map_err(|_| not_ours())?;
    if version > crate::db::schema_version() {
        return Err(AppError::BadRequest(
            "that backup was made by a NEWER version of Easy Bitcoin Payments than this server runs. Update this server first, then try again; nothing was changed".into(),
        ));
    }
    let count = |table: &str| -> Result<i64, AppError> {
        conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
            .map_err(|_| not_ours())
    };
    let staged = Staged {
        stores: count("stores")?,
        orders: count("invoices")?,
    };
    if verify_current_key {
        verify_env_key_unlocks_db(&conn)?;
    }
    Ok(staged)
}

fn check_database_file(path: &Path) -> Result<Staged, AppError> {
    check_database_file_inner(path, false)
}

/// Write database bytes to a private temporary file and verify via [`check_database_file_inner`].
fn check_database(
    bytes: &[u8],
    scratch_dir: &Path,
    verify_current_key: bool,
) -> Result<Staged, AppError> {
    let tmp = scratch_dir.join(format!(
        ".ebp-restore-check-{}.tmp",
        crate::util::random_hex(8)
    ));
    let result = (|| -> Result<Staged, AppError> {
        write_private(&tmp, bytes)
            .map_err(|e| AppError::Internal(format!("could not check the backup: {e}")))?;
        check_database_file_inner(&tmp, verify_current_key)
    })();
    // Our private copy (never the real database), with any side files SQLite
    // made while looking at it.
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", tmp.display()));
    }
    result
}

fn stage_restore_refs(
    entries: &[(&str, &[u8])],
    data_dir: &Path,
    env_key_configured: bool,
) -> Result<Staged, AppError> {
    let find = |name: &str| entries.iter().find(|(n, _)| *n == name).map(|(_, d)| *d);
    let Some(db_bytes) = find("ebp.sqlite3") else {
        return Err(AppError::BadRequest(
            "that backup has no order history and settings inside it; nothing was changed".into(),
        ));
    };

    let staged_key_text: Option<zeroize::Zeroizing<String>> = match find("ebp.key") {
        Some(key_bytes) => {
            let key_text =
                zeroize::Zeroizing::new(String::from_utf8(key_bytes.to_vec()).unwrap_or_default());
            crate::secrets::parse_key_hex(&key_text).map_err(|_| {
                AppError::BadRequest(
                    "the encryption key inside that backup is damaged; nothing was changed".into(),
                )
            })?;
            if env_key_configured {
                let current_hex = zeroize::Zeroizing::new(crate::secrets::get().key_hex());
                if !crate::auth::ct_eq(key_text.trim(), current_hex.as_str()) {
                    return Err(AppError::BadRequest(
                        "This server uses EBP_KEY_ENCRYPTION_KEY, which does not match the encryption key inside that backup file. Set EBP_KEY_ENCRYPTION_KEY to the key from your old server (or unset it to restore the key from the backup) and try again.".into(),
                    ));
                }
                None
            } else {
                Some(key_text)
            }
        }
        None => {
            if !env_key_configured {
                return Err(AppError::BadRequest(
                    "that backup has no encryption key inside it, so your stored secrets could not be read back; if that server used EBP_KEY_ENCRYPTION_KEY, set the same key on this server and try again; nothing was changed".into(),
                ));
            }
            None
        }
    };

    let io = |e: std::io::Error| AppError::Internal(format!("could not stage the restore: {e}"));
    crate::db::create_private_dir(data_dir).map_err(io)?;
    let staged = check_database(db_bytes, data_dir, env_key_configured)?;

    let pending = data_dir.join(PENDING_DIR);
    if pending.exists() {
        std::fs::remove_dir_all(&pending).map_err(io)?;
    }
    crate::db::create_private_dir(&pending).map_err(io)?;
    write_private(&pending.join("ebp.sqlite3"), db_bytes).map_err(io)?;
    if let Some(key_text) = staged_key_text {
        write_private(&pending.join("ebp.key"), key_text.trim().as_bytes()).map_err(io)?;
    } else {
        write_private(&pending.join(ENV_KEY_MARKER), b"env").map_err(io)?;
    }
    // Written last: a half-staged folder is never applied.
    write_private(&pending.join(READY_MARKER), b"ok").map_err(io)?;
    Ok(staged)
}

/// Check a backup's database and key and leave them in the staging folder
/// beside the database for the next start. Never touches the live database,
/// key or wallet. Any wallet files in the bundle are ignored on purpose.
pub fn stage_restore(entries: &[Entry], data_dir: &Path) -> Result<Staged, AppError> {
    stage_restore_with_env_key(entries, data_dir, false)
}

/// Like [`stage_restore`], allowing keyless bundles (or bundles whose `ebp.key`
/// matches the configured environment key) when `env_key_configured` is true.
pub fn stage_restore_with_env_key(
    entries: &[Entry],
    data_dir: &Path,
    env_key_configured: bool,
) -> Result<Staged, AppError> {
    let refs: Vec<(&str, &[u8])> = entries
        .iter()
        .map(|e| (e.name.as_str(), e.data.as_slice()))
        .collect();
    stage_restore_refs(&refs, data_dir, env_key_configured)
}

/// Decrypt an uploaded backup bundle in place and stage its database and key
/// without allocating extra ciphertext or per-entry copies (~1x peak RAM).
pub fn open_and_stage_restore_in_place(
    bytes: &mut [u8],
    password: &str,
    data_dir: &Path,
) -> Result<Staged, AppError> {
    open_and_stage_restore_in_place_with_env_key(bytes, password, data_dir, false)
}

/// Like [`open_and_stage_restore_in_place`], supporting keyless bundles when
/// `EBP_KEY_ENCRYPTION_KEY` is configured on this server.
pub fn open_and_stage_restore_in_place_with_env_key(
    bytes: &mut [u8],
    password: &str,
    data_dir: &Path,
    env_key_configured: bool,
) -> Result<Staged, AppError> {
    let plain = ZeroizeOnDrop(decrypt_in_place(bytes, password)?);
    let refs = decode_refs(plain.0)?;
    stage_restore_refs(&refs, data_dir, env_key_configured)
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Run once at startup, BEFORE the key or the database is opened. If a staged
/// restore is waiting, put its database and key in place and move the files
/// they replace into `restore-previous-<time>/` (never deleted). Refuses, and
/// sets the staged files aside as `restore-refused-<time>/`, when the staging
/// is incomplete or damaged, or when this server already finished setup or
/// already holds orders: a restore never overwrites a working server.
///
/// Returns a plain sentence about what happened, `Ok(None)` when nothing was
/// waiting.
pub fn apply_pending_restore(database_path: &str) -> Result<Option<String>, String> {
    apply_pending_restore_with_env_key(database_path, false)
}

/// Like [`apply_pending_restore`], allowing a staged keyless restore when
/// `EBP_KEY_ENCRYPTION_KEY` is configured and `ENV_KEY_MARKER` was written.
pub fn apply_pending_restore_with_env_key(
    database_path: &str,
    env_key_configured: bool,
) -> Result<Option<String>, String> {
    if database_path == ":memory:" {
        return Ok(None);
    }
    let dir = data_dir_of(database_path);
    let pending = dir.join(PENDING_DIR);
    if !pending.is_dir() {
        return Ok(None);
    }
    let refuse = |why: String| -> Result<Option<String>, String> {
        let aside = dir.join(format!("restore-refused-{}", unix_now()));
        let _ = std::fs::rename(&pending, &aside);
        Err(format!(
            "a staged restore was NOT applied ({why}); its files were set aside in {}",
            aside.display()
        ))
    };

    let staged_db = pending.join("ebp.sqlite3");
    let staged_key = pending.join("ebp.key");
    let env_key_marker = pending.join(ENV_KEY_MARKER).is_file();
    let keyless_env_restore = env_key_configured && env_key_marker && !staged_key.is_file();
    if !pending.join(READY_MARKER).is_file()
        || !staged_db.is_file()
        || (!staged_key.is_file() && !keyless_env_restore)
    {
        if env_key_marker && !env_key_configured {
            return refuse(
                "the staged backup expects EBP_KEY_ENCRYPTION_KEY to be set in the environment"
                    .into(),
            );
        }
        return refuse("the staged files were incomplete".into());
    }
    if let Err(e) = check_database_file(&staged_db) {
        return refuse(format!("the staged database failed its check: {e}"));
    }

    // The network chosen on the setup page (with the restored words) must
    // agree with the server the backup came from; an older backup that does
    // not say keeps the choice made now.
    let read_mode = |path: &Path| -> Option<String> {
        let conn = rusqlite::Connection::open_with_flags(
            path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE,
        )
        .ok()?;
        conn.query_row(
            "SELECT value FROM settings WHERE key = ?1",
            [crate::config::SERVER_MODE_KEY],
            |r| r.get::<_, String>(0),
        )
        .ok()
    };
    let live_db = Path::new(database_path);
    let chosen_mode = if live_db.exists() {
        read_mode(live_db)
    } else {
        None
    };
    let backup_mode = read_mode(&staged_db);
    if let (Some(chosen), Some(backup)) = (&chosen_mode, &backup_mode) {
        if chosen != backup {
            return refuse(format!(
                "the backup is from a {} server, but this server was set up for {}",
                if backup == "live" {
                    "real-money (mainnet)"
                } else {
                    "play-money (signet)"
                },
                if chosen == "live" {
                    "real money (mainnet)"
                } else {
                    "play money (signet)"
                }
            ));
        }
    }
    if live_db.exists() {
        // A look at what is there now. Anything that cannot be read
        // counts as "nothing of value", but a finished setup or any order
        // means a real server: never replace that.
        let mut finished = false;
        let mut orders = 0i64;
        // (Opened read-write only so SQLite can read a leftover write-ahead
        // log; nothing is written.)
        if let Ok(conn) = rusqlite::Connection::open_with_flags(
            live_db,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE,
        ) {
            finished = conn
                .query_row(
                    "SELECT value FROM settings WHERE key = 'setup_complete'",
                    [],
                    |r| r.get::<_, String>(0),
                )
                .map(|v| v == "true")
                .unwrap_or(false);
            orders = conn
                .query_row("SELECT COUNT(*) FROM invoices", [], |r| r.get(0))
                .unwrap_or(0);
        }
        if finished || orders > 0 {
            return refuse("this server has already finished setup or holds orders".into());
        }
    }

    // Move what is there aside, then move the staged files in. If anything
    // fails halfway, put the originals back.
    let aside = dir.join(format!("restore-previous-{}", unix_now()));
    crate::db::create_private_dir(&aside)
        .map_err(|e| format!("could not make {}: {e}", aside.display()))?;
    let wal = PathBuf::from(format!("{database_path}-wal"));
    let shm = PathBuf::from(format!("{database_path}-shm"));
    let live_key = dir.join("ebp.key");
    let mut originals = vec![live_db.to_path_buf(), wal, shm];
    if staged_key.is_file() {
        originals.push(live_key.clone());
    }
    let mut moved: Vec<(PathBuf, PathBuf)> = Vec::new();
    let undo = |moved: &[(PathBuf, PathBuf)]| {
        for (from, to) in moved.iter().rev() {
            let _ = std::fs::rename(to, from);
        }
    };
    for original in originals {
        if !original.exists() {
            continue;
        }
        let Some(name) = original.file_name() else {
            continue;
        };
        let target = aside.join(name);
        if let Err(e) = std::fs::rename(&original, &target) {
            undo(&moved);
            return Err(format!("could not move {} aside: {e}", original.display()));
        }
        moved.push((original, target));
    }
    if let Err(e) = std::fs::rename(&staged_db, live_db) {
        undo(&moved);
        return Err(format!("could not put the restored database in place: {e}"));
    }
    if staged_key.is_file() {
        if let Err(e) = std::fs::rename(&staged_key, &live_key) {
            let _ = std::fs::rename(live_db, &staged_db);
            undo(&moved);
            return Err(format!("could not put the restored key in place: {e}"));
        }
    }
    if let (Some(chosen), None) = (&chosen_mode, &backup_mode) {
        if let Ok(conn) = rusqlite::Connection::open(live_db) {
            let _ = crate::config::save_mode(&conn, chosen);
        }
    }
    let _ = std::fs::remove_dir_all(&pending);
    if keyless_env_restore {
        Ok(Some(format!(
            "restored your order history and settings from the backup (keeping EBP_KEY_ENCRYPTION_KEY); the files they replaced are kept in {}",
            aside.display()
        )))
    } else {
        Ok(Some(format!(
            "restored your order history, settings and encryption key from the backup; the files they replaced are kept in {}",
            aside.display()
        )))
    }
}

fn write_private(path: &Path, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(path)?;
    f.write_all(data)?;
    f.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Vec<Entry> {
        vec![
            Entry {
                name: "ebp.sqlite3".into(),
                data: b"database bytes".to_vec(),
            },
            Entry {
                name: "barkd/wallet/state.db".into(),
                data: vec![0u8, 1, 2, 255],
            },
        ]
    }

    const PW: &str = "correct horse battery";

    #[test]
    fn inspect_lists_names_and_sizes_and_refuses_a_wrong_password() {
        let entries = vec![
            Entry {
                name: "ebp.sqlite3".into(),
                data: vec![1, 2, 3],
            },
            Entry {
                name: "barkd/db.sqlite".into(),
                data: vec![9; 10],
            },
        ];
        let sealed = seal_with(&entries, "a good long password", 1_000).unwrap();
        let listed = inspect(&sealed, "a good long password").unwrap();
        assert_eq!(
            listed,
            vec![
                ("ebp.sqlite3".to_string(), 3),
                ("barkd/db.sqlite".to_string(), 10)
            ]
        );
        assert!(inspect(&sealed, "the wrong password!!").is_err());
    }

    #[test]
    fn round_trip_and_nothing_readable_in_the_file() {
        let sealed = seal_with(&sample(), PW, 1_000).unwrap();
        assert!(!sealed.windows(8).any(|w| w == b"database"));
        assert_eq!(open(&sealed, PW).unwrap(), sample());
    }

    #[test]
    fn wrong_password_fails() {
        let sealed = seal_with(&sample(), PW, 1_000).unwrap();
        assert!(open(&sealed, "another long password").is_err());
    }

    #[test]
    fn any_tampering_fails() {
        let sealed = seal_with(&sample(), PW, 1_000).unwrap();
        for i in [0usize, 9, 20, 35, HEADER_LEN + 3, sealed.len() - 1] {
            let mut bad = sealed.clone();
            bad[i] ^= 1;
            assert!(open(&bad, PW).is_err(), "byte {i} flip was accepted");
        }
        assert!(open(&sealed[..sealed.len() - 1], PW).is_err());
        assert!(open(&sealed[..10], PW).is_err());
        assert!(open(b"", PW).is_err());
    }

    #[test]
    fn two_seals_differ() {
        let a = seal_with(&sample(), PW, 1_000).unwrap();
        let b = seal_with(&sample(), PW, 1_000).unwrap();
        assert_ne!(a, b);
    }

    #[test]
    fn unsafe_names_are_refused_on_open() {
        for bad in [
            "../evil",
            "/etc/passwd",
            "a/../b",
            "a//b",
            "",
            "a b",
            "x\\y",
        ] {
            let sealed = seal_with(
                &[Entry {
                    name: bad.into(),
                    data: vec![1],
                }],
                PW,
                1_000,
            )
            .unwrap();
            assert!(open(&sealed, PW).is_err(), "{bad:?} was accepted");
        }
    }

    #[test]
    fn password_rules() {
        assert!(validate_password("short").is_err());
        assert!(validate_password(PW).is_ok());
        assert!(validate_password("passwordpassword").is_err());
        assert!(validate_password(&"x".repeat(201)).is_err());
    }

    fn tmpdir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("ebp-bk-{tag}-{}", crate::util::random_hex(6)));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// A real EBP database file (all migrations run) with a setup flag, a
    /// store and `orders` orders, for the restore tests.
    fn real_db(path: &Path, setup_complete: bool, orders: i64, store: &str) {
        drop(crate::db::Db::open(&path.to_string_lossy()).unwrap());
        let c = rusqlite::Connection::open(path).unwrap();
        c.execute(
            "INSERT INTO settings (key, value, updated_at) VALUES ('setup_complete', ?1, 0)",
            [if setup_complete { "true" } else { "false" }],
        )
        .unwrap();
        c.execute(
            "INSERT INTO stores (id, name, created_at) VALUES ('s1', ?1, 1)",
            [store],
        )
        .unwrap();
        for n in 0..orders {
            c.execute(
                "INSERT INTO invoices (id, store_id, status, amount_sats, ark_address, onchain_address, expires_at, created_at) \
                 VALUES (?1, 's1', 'paid', 1000, 'a', 'b', 9, 1)",
                [format!("inv{n}")],
            )
            .unwrap();
        }
    }

    const KEY_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const KEY_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    /// The entries of a backup made on an "old server": a database with 3
    /// orders, a key, and a wallet file that a restore must ignore.
    fn old_server_backup(tag: &str) -> Vec<Entry> {
        let d = tmpdir(tag);
        let db = d.join("old.sqlite3");
        real_db(&db, true, 3, "Old Shop");
        vec![
            Entry {
                name: "ebp.sqlite3".into(),
                data: std::fs::read(&db).unwrap(),
            },
            Entry {
                name: "ebp.key".into(),
                data: KEY_A.as_bytes().to_vec(),
            },
            Entry {
                name: "barkd/wallet/state.db".into(),
                data: vec![7u8; 10],
            },
        ]
    }

    #[test]
    fn the_network_chosen_at_setup_survives_an_older_backup_and_must_match_a_newer_one() {
        // An older backup (no saved network) keeps the choice made now.
        let dir = tmpdir("mode-keep");
        let live = dir.join("ebp.sqlite3");
        real_db(&live, false, 0, "Fresh Shop");
        crate::config::save_mode(&rusqlite::Connection::open(&live).unwrap(), "live").unwrap();
        std::fs::write(dir.join("ebp.key"), KEY_B).unwrap();
        stage_restore(&old_server_backup("mode-keep-src"), &dir).unwrap();
        apply_pending_restore(&live.to_string_lossy())
            .unwrap()
            .unwrap();
        let c = rusqlite::Connection::open(&live).unwrap();
        assert_eq!(
            crate::config::saved_mode(&c).unwrap().as_deref(),
            Some("live")
        );

        // A backup from a play-money server onto a server set up for real
        // money: refused, nothing replaced.
        let dir = tmpdir("mode-clash");
        let live = dir.join("ebp.sqlite3");
        real_db(&live, false, 0, "Fresh Shop");
        crate::config::save_mode(&rusqlite::Connection::open(&live).unwrap(), "live").unwrap();
        std::fs::write(dir.join("ebp.key"), KEY_B).unwrap();
        let mut entries = old_server_backup("mode-clash-src");
        let src = tmpdir("mode-clash-db").join("b.sqlite3");
        std::fs::write(&src, &entries[0].data).unwrap();
        crate::config::save_mode(&rusqlite::Connection::open(&src).unwrap(), "test").unwrap();
        entries[0].data = std::fs::read(&src).unwrap();
        stage_restore(&entries, &dir).unwrap();
        let err = apply_pending_restore(&live.to_string_lossy()).unwrap_err();
        assert!(err.contains("play-money (signet) server"), "{err}");
        assert_eq!(std::fs::read_to_string(dir.join("ebp.key")).unwrap(), KEY_B);
    }

    #[test]
    fn a_staged_backup_replaces_a_fresh_server_and_keeps_what_it_replaced() {
        let dir = tmpdir("apply");
        let live = dir.join("ebp.sqlite3");
        // The new server's own state: first boot made a database and a key.
        real_db(&live, false, 0, "Fresh Shop");
        std::fs::write(dir.join("ebp.key"), KEY_B).unwrap();

        let staged = stage_restore(&old_server_backup("apply-src"), &dir).unwrap();
        assert_eq!(
            staged,
            Staged {
                orders: 3,
                stores: 1
            }
        );
        // Staging alone changes nothing live, and ignores the wallet files.
        assert_eq!(std::fs::read_to_string(dir.join("ebp.key")).unwrap(), KEY_B);
        assert!(!dir.join(PENDING_DIR).join("barkd").exists());

        let said = apply_pending_restore(&live.to_string_lossy())
            .unwrap()
            .unwrap();
        assert!(said.contains("restore-previous-"));

        // The old server's database and key are in place...
        assert_eq!(std::fs::read_to_string(dir.join("ebp.key")).unwrap(), KEY_A);
        let c = rusqlite::Connection::open(&live).unwrap();
        let name: String = c
            .query_row("SELECT name FROM stores", [], |r| r.get(0))
            .unwrap();
        assert_eq!(name, "Old Shop");
        let orders: i64 = c
            .query_row("SELECT COUNT(*) FROM invoices", [], |r| r.get(0))
            .unwrap();
        assert_eq!(orders, 3);
        // ...the staging folder is gone, and nothing was deleted.
        assert!(!dir.join(PENDING_DIR).exists());
        let aside: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("restore-previous-")
            })
            .collect();
        assert_eq!(aside.len(), 1);
        let kept_key = std::fs::read_to_string(aside[0].path().join("ebp.key")).unwrap();
        assert_eq!(kept_key, KEY_B);
        assert!(aside[0].path().join("ebp.sqlite3").is_file());
        // Nothing waiting any more.
        assert_eq!(
            apply_pending_restore(&live.to_string_lossy()).unwrap(),
            None
        );
    }

    #[test]
    fn a_staged_backup_never_replaces_a_finished_or_busy_server() {
        for (complete, orders) in [(true, 0), (false, 2)] {
            let dir = tmpdir("busy");
            let live = dir.join("ebp.sqlite3");
            real_db(&live, complete, orders, "Working Shop");
            std::fs::write(dir.join("ebp.key"), KEY_B).unwrap();
            stage_restore(&old_server_backup("busy-src"), &dir).unwrap();

            let err = apply_pending_restore(&live.to_string_lossy()).unwrap_err();
            assert!(err.contains("NOT applied"), "{err}");
            // The working server is untouched and the staged files are kept aside.
            assert_eq!(std::fs::read_to_string(dir.join("ebp.key")).unwrap(), KEY_B);
            let c = rusqlite::Connection::open(&live).unwrap();
            let name: String = c
                .query_row("SELECT name FROM stores", [], |r| r.get(0))
                .unwrap();
            assert_eq!(name, "Working Shop");
            assert!(!dir.join(PENDING_DIR).exists());
            assert!(std::fs::read_dir(&dir)
                .unwrap()
                .filter_map(|e| e.ok())
                .any(|e| e
                    .file_name()
                    .to_string_lossy()
                    .starts_with("restore-refused-")));
        }
    }

    #[test]
    fn a_restore_onto_an_empty_data_folder_works() {
        // No database or key yet at all (nothing has booted).
        let dir = tmpdir("empty");
        let live = dir.join("ebp.sqlite3");
        stage_restore(&old_server_backup("empty-src"), &dir).unwrap();
        assert!(apply_pending_restore(&live.to_string_lossy())
            .unwrap()
            .is_some());
        assert!(live.is_file());
        assert_eq!(std::fs::read_to_string(dir.join("ebp.key")).unwrap(), KEY_A);
    }

    #[test]
    fn staging_refuses_a_backup_that_cannot_be_used() {
        let dir = tmpdir("junk");
        let good = old_server_backup("junk-src");
        let with = |name: &str, data: &[u8]| -> Vec<Entry> {
            good.iter()
                .map(|e| {
                    if e.name == name {
                        Entry {
                            name: e.name.clone(),
                            data: data.to_vec(),
                        }
                    } else {
                        e.clone()
                    }
                })
                .collect()
        };
        // Not a database; a damaged key; no database; no key.
        assert!(stage_restore(&with("ebp.sqlite3", b"not a database at all"), &dir).is_err());
        assert!(stage_restore(&with("ebp.key", b"too short"), &dir).is_err());
        let no_db: Vec<Entry> = good
            .iter()
            .filter(|e| e.name != "ebp.sqlite3")
            .cloned()
            .collect();
        assert!(stage_restore(&no_db, &dir).is_err());
        let no_key: Vec<Entry> = good
            .iter()
            .filter(|e| e.name != "ebp.key")
            .cloned()
            .collect();
        assert!(stage_restore(&no_key, &dir).is_err());
        // A refused backup leaves no staging folder behind.
        assert!(!dir.join(PENDING_DIR).exists());
    }

    #[test]
    fn a_database_from_a_newer_version_is_refused() {
        let dir = tmpdir("newer");
        let db = dir.join("newer.sqlite3");
        real_db(&db, true, 0, "Shop");
        {
            let c = rusqlite::Connection::open(&db).unwrap();
            c.pragma_update(None, "user_version", crate::db::schema_version() + 1)
                .unwrap();
        }
        let entries = vec![
            Entry {
                name: "ebp.sqlite3".into(),
                data: std::fs::read(&db).unwrap(),
            },
            Entry {
                name: "ebp.key".into(),
                data: KEY_A.as_bytes().to_vec(),
            },
        ];
        let err = stage_restore(&entries, &dir).unwrap_err();
        assert!(format!("{err:?}").contains("NEWER"), "{err:?}");
        assert!(!dir.join(PENDING_DIR).exists());
    }

    #[test]
    fn a_half_staged_folder_is_set_aside_not_applied() {
        let dir = tmpdir("half");
        let live = dir.join("ebp.sqlite3");
        real_db(&live, false, 0, "Fresh Shop");
        let pending = dir.join(PENDING_DIR);
        std::fs::create_dir_all(&pending).unwrap();
        std::fs::write(pending.join("ebp.sqlite3"), b"partial").unwrap();
        // No key and no ready marker: never applied.
        assert!(apply_pending_restore(&live.to_string_lossy()).is_err());
        assert!(!pending.exists());
        let c = rusqlite::Connection::open(&live).unwrap();
        let name: String = c
            .query_row("SELECT name FROM stores", [], |r| r.get(0))
            .unwrap();
        assert_eq!(name, "Fresh Shop");
    }

    #[test]
    fn restore_writes_private_files_and_refuses_a_busy_folder() {
        let base = tmpdir("restore");
        let dest = base.join("out");
        restore_to(&sample(), &dest).unwrap();
        assert_eq!(
            std::fs::read(dest.join("ebp.sqlite3")).unwrap(),
            b"database bytes"
        );
        assert_eq!(
            std::fs::read(dest.join("barkd/wallet/state.db")).unwrap(),
            vec![0u8, 1, 2, 255]
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let m = std::fs::metadata(dest.join("ebp.sqlite3"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(m & 0o077, 0);
        }
        // Second restore into the same (now busy) folder is refused.
        assert!(restore_to(&sample(), &dest).is_err());
        // An existing EMPTY folder is fine.
        let empty = base.join("empty");
        std::fs::create_dir_all(&empty).unwrap();
        restore_to(&sample(), &empty).unwrap();
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn wallet_folder_is_snapshotted_skipping_sidecars_and_symlinks() {
        let base = tmpdir("wallet");
        let wd = base.join("barkd");
        std::fs::create_dir_all(wd.join("sub")).unwrap();
        {
            let c = rusqlite::Connection::open(wd.join("db.sqlite")).unwrap();
            c.execute_batch("CREATE TABLE t(x); INSERT INTO t VALUES (42);")
                .unwrap();
        }
        std::fs::write(wd.join("db.sqlite-wal"), b"junk").unwrap();
        std::fs::write(wd.join("sub/seed.bin"), b"seedfile").unwrap();
        // Lock files and the debug log are not worth backing up.
        std::fs::write(wd.join("LOCK"), b"1\n").unwrap();
        std::fs::write(wd.join("barkd.lock"), b"1\n").unwrap();
        std::fs::write(wd.join("debug.log"), b"noise").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("/etc/hostname", wd.join("link")).unwrap();
        let entries = wallet_entries(&wd).unwrap();
        let names: Vec<_> = entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, vec!["barkd/db.sqlite", "barkd/sub/seed.bin"]);
        // The snapshot is a real, readable database.
        let out = base.join("restored");
        restore_to(&entries, &out).unwrap();
        let c = rusqlite::Connection::open(out.join("barkd/db.sqlite")).unwrap();
        let v: i64 = c.query_row("SELECT x FROM t", [], |r| r.get(0)).unwrap();
        assert_eq!(v, 42);
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn database_entry_drops_sessions_and_two_step_secrets() {
        let db_conn = rusqlite::Connection::open_in_memory().unwrap();
        db_conn
            .execute_batch(
                "CREATE TABLE admin_sessions(token_hash TEXT); \
                 INSERT INTO admin_sessions VALUES ('secret-session'); \
                 CREATE TABLE admin_totp(secret_enc TEXT); \
                 INSERT INTO admin_totp VALUES ('secret'); \
                 CREATE TABLE admin_recovery_codes(code_hash TEXT); \
                 INSERT INTO admin_recovery_codes VALUES ('hash'); \
                 CREATE TABLE admin_passkeys(credential_id TEXT); \
                 INSERT INTO admin_passkeys VALUES ('key'); \
                 CREATE TABLE keep(x); INSERT INTO keep VALUES (7);",
            )
            .unwrap();
        let e = database_entry(&db_conn).unwrap();
        assert_eq!(e.name, "ebp.sqlite3");
        let base = tmpdir("dbentry");
        let f = base.join("x.sqlite3");
        std::fs::write(&f, &e.data).unwrap();
        let c = rusqlite::Connection::open(&f).unwrap();
        let n: i64 = c
            .query_row("SELECT count(*) FROM admin_sessions", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 0);
        for table in ["admin_totp", "admin_recovery_codes", "admin_passkeys"] {
            let n: i64 = c
                .query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
                .unwrap();
            assert_eq!(n, 0, "{table} must not travel in a backup");
        }
        let k: i64 = c.query_row("SELECT x FROM keep", [], |r| r.get(0)).unwrap();
        assert_eq!(k, 7);
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn fuzz_decode_never_panics_and_only_yields_safe_entries() {
        use crate::fuzz::{cases, Rng};

        let valid = encode(&sample()).unwrap();
        for case in 0..cases(4_000) {
            let mut rng = Rng::for_case(0xBA4B, case);
            let raw = match rng.below(3) {
                0 => rng.mutate(&valid),
                1 => rng.bytes(256),
                _ => {
                    let mut v = Vec::new();
                    let count = rng.below(5) as u32;
                    if rng.below(4) == 0 {
                        v.extend_from_slice(&(rng.next() as u32).to_be_bytes());
                    } else {
                        v.extend_from_slice(&count.to_be_bytes());
                    }
                    for _ in 0..count {
                        let name: Vec<u8> = match rng.below(4) {
                            0 => b"barkd/wallet/state.db".to_vec(),
                            1 => b"../evil".to_vec(),
                            2 => rng.bytes(24),
                            _ => Vec::new(),
                        };
                        v.extend_from_slice(&(name.len() as u16).to_be_bytes());
                        v.extend_from_slice(&name);
                        let claimed = match rng.below(4) {
                            0 => rng.next(),
                            1 => u64::MAX,
                            2 => 0,
                            _ => rng.below(64),
                        };
                        v.extend_from_slice(&claimed.to_be_bytes());
                        let actual = rng.below(claimed.min(32) + 1) as usize;
                        for _ in 0..actual {
                            v.push(rng.next() as u8);
                        }
                    }
                    if rng.below(2) == 0 {
                        v.push(rng.next() as u8);
                    }
                    v
                }
            };
            if let Ok(entries) = decode(&raw) {
                assert!(entries.len() <= MAX_ENTRIES, "case {case}");
                let mut total = 0usize;
                for e in &entries {
                    assert!(valid_name(&e.name), "case {case}: unsafe name {:?}", e.name);
                    total = total.saturating_add(e.data.len());
                    assert!(total <= MAX_TOTAL_BYTES, "case {case}: too large");
                }
            }
        }
    }

    #[test]
    fn fuzz_open_and_inspect_never_panic_and_agree_on_damaged_bundles() {
        use crate::fuzz::{cases, Rng};

        let sealed = seal_with(&sample(), PW, MIN_ITERATIONS).unwrap();
        // The iteration range is checked before PBKDF2 runs, so these are cheap.
        for iterations in [0u32, MIN_ITERATIONS - 1, MAX_ITERATIONS + 1, u32::MAX] {
            let mut bad = sealed.clone();
            bad[8..12].copy_from_slice(&iterations.to_be_bytes());
            assert!(open(&bad, PW).is_err(), "iterations {iterations}");
            assert!(inspect(&bad, PW).is_err(), "iterations {iterations}");
        }
        for case in 0..cases(300) {
            let mut rng = Rng::for_case(0xBA4C, case);
            let mut bad = match rng.below(4) {
                0 => rng.mutate(&sealed),
                1 => rng.bytes(120),
                2 => sealed[..rng.below(sealed.len() as u64 + 1) as usize].to_vec(),
                _ => {
                    let mut v = sealed.clone();
                    let i = rng.below(v.len() as u64) as usize;
                    v[i] ^= 1 + (rng.next() % 255) as u8;
                    v
                }
            };
            // A random valid-looking header must not turn into millions of PBKDF2 rounds;
            // the iteration bounds themselves are checked above.
            if bad.len() >= HEADER_LEN && &bad[..8] == MAGIC {
                bad[8..12].copy_from_slice(&MIN_ITERATIONS.to_be_bytes());
            }
            let opened = open(&bad, PW);
            let inspected = inspect(&bad, PW);
            match opened {
                Ok(list) => {
                    let listed: Vec<(String, usize)> = list
                        .iter()
                        .map(|e| (e.name.clone(), e.data.len()))
                        .collect();
                    assert!(list.iter().all(|e| valid_name(&e.name)), "case {case}");
                    assert_eq!(
                        inspected.unwrap(),
                        listed,
                        "case {case}: open and inspect disagree"
                    );
                }
                Err(_) => assert!(
                    inspected.is_err(),
                    "case {case}: inspect accepted what open refused"
                ),
            }
        }
    }

    #[test]
    fn valid_name_accepts_only_plain_relative_paths() {
        use crate::fuzz::{cases, Rng};

        assert!(valid_name(&"a".repeat(200)));
        assert!(!valid_name(&"a".repeat(201)));
        for good in ["ebp.sqlite3", "barkd/wallet/state.db", "a_b-c.1"] {
            assert!(valid_name(good), "{good:?}");
        }
        for bad in [
            "",
            ".",
            "..",
            "/a",
            "a/",
            "a//b",
            "a/./b",
            "a/../b",
            "a b",
            "a\\b",
            "a\0b",
            "a:b",
            "é",
            &"a".repeat(201),
        ] {
            assert!(!valid_name(bad), "{bad:?} must be refused");
        }
        for case in 0..cases(2_000) {
            let mut rng = Rng::for_case(0xBA4D, case);
            let raw = if rng.below(3) == 0 {
                rng.bytes(40)
            } else {
                let seeds: &[&[u8]] = &[
                    b"barkd/wallet/state.db",
                    b"../evil",
                    b"a//b",
                    b"a/./b",
                    b"ebp.sqlite3",
                ];
                let seed = seeds[rng.below(seeds.len() as u64) as usize];
                rng.mutate(seed)
            };
            let s = String::from_utf8_lossy(&raw);
            if valid_name(&s) {
                assert!(!s.is_empty() && s.len() <= 200 && !s.starts_with('/'));
                assert!(s
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '/')));
                assert!(s.split('/').all(|c| !c.is_empty() && c != "." && c != ".."));
            }
        }
    }

    #[test]
    fn restore_to_refuses_unsafe_names_and_never_writes_outside_dest() {
        let base = tmpdir("restore-safe");
        let dest = base.join("out");
        let escaped = base.join("evil.txt");
        let bad = vec![
            Entry {
                name: "../evil.txt".into(),
                data: b"escape".to_vec(),
            },
            Entry {
                name: "ok.sqlite3".into(),
                data: b"ok".to_vec(),
            },
        ];
        assert!(restore_to(&bad, &dest).is_err());
        assert!(
            !escaped.exists(),
            "a traversal entry was written outside dest"
        );

        let good = vec![Entry {
            name: "sub/data.bin".into(),
            data: vec![1, 2, 3],
        }];
        let dest2 = base.join("good");
        restore_to(&good, &dest2).unwrap();
        assert_eq!(
            std::fs::read(dest2.join("sub/data.bin")).unwrap(),
            vec![1, 2, 3]
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dest2.join("sub/data.bin"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o077, 0);
        }
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn database_entry_scrubs_totp_passkey_recovery_and_session_bytes_from_raw_sqlite() {
        let dir = tmpdir("scrub-2fa");
        let path = dir.join("ebp.sqlite3");
        let _db = crate::db::Db::open(path.to_str().unwrap()).unwrap();
        let conn = rusqlite::Connection::open(&path).unwrap();

        let totp_marker = "enc:v1:deadbeef0123456789abcdef0123456789abcdef0123456789abcdef";
        let session_marker = "sess_hash_marker_99887766554433221100";
        let recovery_marker = "recov_hash_marker_11223344556677889900";
        let passkey_marker = "passkey_cred_marker_aabbccddeeff00112233";

        conn.execute(
            "INSERT INTO admin_totp (id, secret_enc, enabled, last_step, fail_count, locked_until, created_at)
             VALUES (1, ?1, 1, 0, 0, 0, 1000)",
            [totp_marker],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO admin_sessions (token_hash, csrf, created_at, expires_at, last_seen)
             VALUES (?1, 'csrf-marker', 1000, 9999, 1000)",
            [session_marker],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO admin_recovery_codes (code_hash, used_at) VALUES (?1, NULL)",
            [recovery_marker],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO admin_passkeys (credential_id, public_key, sign_count, name, backup_eligible, backed_up, created_at)
             VALUES (?1, X'AABBCCDD', 0, 'My Phone', 0, 0, 1000)",
            [passkey_marker],
        )
        .unwrap();

        let entry = database_entry(&conn).unwrap();
        let raw = &entry.data;
        for (label, needle) in [
            ("admin_totp.secret_enc", totp_marker.as_bytes()),
            ("admin_sessions.token_hash", session_marker.as_bytes()),
            ("admin_recovery_codes.code_hash", recovery_marker.as_bytes()),
            ("admin_passkeys.credential_id", passkey_marker.as_bytes()),
        ] {
            assert!(
                !raw.windows(needle.len()).any(|w| w == needle),
                "raw backup SQLite bytes must not retain deleted {label}"
            );
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn password_length_boundaries_scratch_dir_drop_and_encode_entry_cap() {
        // Exact MIN_PASSWORD_LEN and MAX_PASSWORD_LEN boundaries.
        let short = "a1B!c2D@e3F#g4H"; // 15 chars (< 16)
        assert_eq!(short.chars().count(), MIN_PASSWORD_LEN - 1);
        assert!(validate_password(short).is_err());

        let exact_min = "k9!mP2$xQ7#vL4@n"; // 16 chars (== MIN_PASSWORD_LEN)
        assert_eq!(exact_min.chars().count(), MIN_PASSWORD_LEN);
        assert!(validate_password(exact_min).is_ok());

        let exact_max = format!("k9!mP2$x{}", "z".repeat(MAX_PASSWORD_LEN - 8));
        assert_eq!(exact_max.chars().count(), MAX_PASSWORD_LEN);
        assert!(validate_password(&exact_max).is_ok());

        let too_long = format!("{exact_max}q");
        assert_eq!(too_long.chars().count(), MAX_PASSWORD_LEN + 1);
        assert!(validate_password(&too_long).is_err());

        // ScratchDir deletes its temporary directory on drop.
        let parent = std::env::temp_dir();
        let created_path = {
            let scratch = ScratchDir::new_in(&parent).unwrap();
            let p = scratch.path().to_path_buf();
            assert!(p.is_dir());
            p
        };
        assert!(
            !created_path.exists(),
            "ScratchDir must remove its temp directory on drop"
        );

        // encode refuses > MAX_ENTRIES while accepting <= MAX_ENTRIES.
        let too_many: Vec<Entry> = (0..=MAX_ENTRIES)
            .map(|i| Entry {
                name: format!("f{i}"),
                data: Vec::new(),
            })
            .collect();
        assert!(encode(&too_many).is_err());
        assert!(encode(&too_many[..MAX_ENTRIES]).is_ok());
    }

    #[test]
    fn in_place_seal_and_streaming_items_match_legacy_wire_format_bit_for_bit() {
        let entries = sample();
        let salt = [0x11u8; 16];
        let nonce = [0x22u8; 12];
        let iterations = MIN_ITERATIONS;

        // Legacy wire format: header || aead::seal(key, nonce, header, encode(entries)).
        let plain = encode(&entries).unwrap();
        let mut legacy = Vec::with_capacity(HEADER_LEN + plain.len() + crate::aead::TAG_LEN);
        legacy.extend_from_slice(MAGIC);
        legacy.extend_from_slice(&iterations.to_be_bytes());
        legacy.extend_from_slice(&salt);
        legacy.extend_from_slice(&nonce);
        let key = derive_key(PW, &salt, iterations);
        let ct = crate::aead::seal(&key, &nonce, &legacy[..HEADER_LEN], &plain);
        legacy.extend_from_slice(&ct);

        // New in-place seal_with_params must produce identical bytes bit-for-bit.
        let in_place = seal_with_params(&entries, PW, iterations, salt, nonce).unwrap();
        assert_eq!(in_place, legacy);

        // Disk-backed streaming seal_items_with_params must also match bit-for-bit.
        let dir = tmpdir("wire-compat");
        let db_file = dir.join("ebp.sqlite3");
        std::fs::write(&db_file, &entries[0].data).unwrap();
        let (file, len) = open_regular_file_nofollow(&db_file).unwrap();
        assert_eq!(len, entries[0].data.len());
        let items = vec![
            BackupItem {
                name: entries[0].name.clone(),
                source: BackupSource::File {
                    file,
                    len,
                    _scratch: None,
                },
            },
            BackupItem::from_entry(entries[1].clone()),
        ];
        let streamed = seal_items_with_params(items, PW, iterations, salt, nonce).unwrap();
        assert_eq!(streamed, legacy);

        // Both standard and in-place open/inspect must decode identically.
        assert_eq!(open(&streamed, PW).unwrap(), entries);
        let mut open_buf = streamed.clone();
        assert_eq!(open_in_place(&mut open_buf, PW).unwrap(), entries);
        let expected_list = vec![
            (entries[0].name.clone(), entries[0].data.len()),
            (entries[1].name.clone(), entries[1].data.len()),
        ];
        assert_eq!(inspect(&streamed, PW).unwrap(), expected_list);
        let mut inspect_buf = streamed.clone();
        assert_eq!(
            inspect_in_place(&mut inspect_buf, PW).unwrap(),
            expected_list
        );

        // Tampering any header, ciphertext, or tag byte must fail in-place open and inspect.
        for i in [0usize, 9, 20, 35, HEADER_LEN + 2, streamed.len() - 1] {
            let mut bad_open = streamed.clone();
            bad_open[i] ^= 1;
            assert!(open_in_place(&mut bad_open, PW).is_err(), "open byte {i}");
            let mut bad_inspect = streamed.clone();
            bad_inspect[i] ^= 1;
            assert!(
                inspect_in_place(&mut bad_inspect, PW).is_err(),
                "inspect byte {i}"
            );
        }

        // In-place CLI restore writes identical files and respects safety checks.
        let dest = dir.join("restored");
        let mut restore_buf = streamed;
        let count = open_and_restore_to_in_place(&mut restore_buf, PW, &dest).unwrap();
        assert_eq!(count, 2);
        assert_eq!(
            std::fs::read(dest.join("ebp.sqlite3")).unwrap(),
            entries[0].data
        );
        assert_eq!(
            std::fs::read(dest.join("barkd/wallet/state.db")).unwrap(),
            entries[1].data
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn in_place_stage_restore_matches_standard_stage_restore() {
        let dir = tmpdir("stage-in-place");
        let entries = old_server_backup("stage-in-place-src");
        let mut sealed = seal_with(&entries, PW, MIN_ITERATIONS).unwrap();
        let staged = open_and_stage_restore_in_place(&mut sealed, PW, &dir).unwrap();
        assert_eq!(
            staged,
            Staged {
                orders: 3,
                stores: 1
            }
        );
        assert!(dir.join(PENDING_DIR).join("ebp.sqlite3").is_file());
        assert_eq!(
            std::fs::read_to_string(dir.join(PENDING_DIR).join("ebp.key")).unwrap(),
            KEY_A
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn read_only_wal_snapshot_sees_uncheckpointed_writes_and_falls_back_on_memory_db() {
        // File-backed WAL database: snapshot runs off the live mutex and sees latest WAL writes.
        let dir = tmpdir("ro-wal-snap");
        let path = dir.join("ebp.sqlite3");
        let db = crate::db::Db::open(path.to_str().unwrap()).unwrap();
        assert!(db.file_path().is_some());
        db.call(|c| {
            crate::settings::set(c, "wal_snap_marker", "fresh-in-wal")?;
            Ok(())
        })
        .await
        .unwrap();

        let raw = snapshot_raw_database_for_db(&db).await.unwrap();
        let entry = scrub_database_snapshot(raw).unwrap();
        let check_path = dir.join("check.sqlite3");
        std::fs::write(&check_path, &entry.data).unwrap();
        let check = rusqlite::Connection::open(&check_path).unwrap();
        let integrity: String = check
            .query_row("PRAGMA integrity_check", [], |r| r.get(0))
            .unwrap();
        assert_eq!(integrity, "ok");
        assert_eq!(
            crate::settings::get(&check, "wal_snap_marker")
                .unwrap()
                .as_deref(),
            Some("fresh-in-wal")
        );
        drop(check);
        drop(db);
        let _ = std::fs::remove_dir_all(dir);

        // In-memory database: file_path() is None and snapshot_raw_database_for_db falls back cleanly.
        let mem = crate::db::Db::open(":memory:").unwrap();
        assert!(mem.file_path().is_none());
        mem.call(|c| {
            crate::settings::set(c, "mem_marker", "ok")?;
            Ok(())
        })
        .await
        .unwrap();
        let mem_raw = snapshot_raw_database_for_db(&mem).await.unwrap();
        let mem_entry = scrub_database_snapshot(mem_raw).unwrap();
        assert!(!mem_entry.data.is_empty());
    }

    #[test]
    fn scrub_database_snapshot_skips_second_vacuum_when_nothing_deleted_and_runs_when_rows_deleted()
    {
        let dir = tmpdir("scrub-skip");
        let path = dir.join("ebp.sqlite3");
        let _db = crate::db::Db::open(path.to_str().unwrap()).unwrap();
        let conn = rusqlite::Connection::open(&path).unwrap();
        crate::settings::set(&conn, "keep_me", "yes").unwrap();

        // Case 1: 0 sensitive rows -> second VACUUM INTO is skipped, snapshot stays clean & valid.
        let raw_clean = snapshot_raw_database(&conn).unwrap();
        let scrubbed_clean = scrub_database_snapshot_to_file(raw_clean).unwrap();
        assert!(
            !scrubbed_clean.scrubbed_vacuum_ran(),
            "second VACUUM INTO should be skipped when 0 rows were deleted"
        );
        {
            let check = rusqlite::Connection::open(scrubbed_clean.path()).unwrap();
            let integrity: String = check
                .query_row("PRAGMA integrity_check", [], |r| r.get(0))
                .unwrap();
            assert_eq!(integrity, "ok");
            let freelist: i64 = check
                .query_row("PRAGMA freelist_count", [], |r| r.get(0))
                .unwrap();
            assert_eq!(freelist, 0);
            assert_eq!(
                crate::settings::get(&check, "keep_me").unwrap().as_deref(),
                Some("yes")
            );
        }

        // Case 2: >=1 sensitive row -> second VACUUM INTO runs and scrubs raw bytes.
        let session_marker = "sess_skip_test_marker_0123456789abcdef";
        conn.execute(
            "INSERT INTO admin_sessions (token_hash, csrf, created_at, expires_at, last_seen)
             VALUES (?1, 'csrf', 1000, 9999, 1000)",
            [session_marker],
        )
        .unwrap();
        let raw_dirty = snapshot_raw_database(&conn).unwrap();
        let scrubbed_dirty = scrub_database_snapshot_to_file(raw_dirty).unwrap();
        assert!(
            scrubbed_dirty.scrubbed_vacuum_ran(),
            "second VACUUM INTO must run when sensitive rows were deleted"
        );
        let raw_bytes = std::fs::read(scrubbed_dirty.path()).unwrap();
        assert!(
            !raw_bytes
                .windows(session_marker.len())
                .any(|w| w == session_marker.as_bytes()),
            "deleted session bytes must not linger after scrub"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn backup_source_file_rejects_growing_shrinking_and_symlinks() {
        let dir = tmpdir("file-eof-check");
        let path = dir.join("snap.sqlite3");
        std::fs::write(&path, b"initial-content").unwrap();

        // Growing between open/stat and streaming read must fail instead of sealing a truncated file.
        let (file, len) = open_regular_file_nofollow(&path).unwrap();
        assert_eq!(len, b"initial-content".len());
        {
            use std::io::Write;
            let mut appender = std::fs::OpenOptions::new()
                .append(true)
                .open(&path)
                .unwrap();
            appender.write_all(b"-extra-bytes").unwrap();
        }
        let items = vec![BackupItem {
            name: "ebp.sqlite3".into(),
            source: BackupSource::File {
                file,
                len,
                _scratch: None,
            },
        }];
        let err =
            seal_items_with_params(items, PW, MIN_ITERATIONS, [1u8; 16], [2u8; 12]).unwrap_err();
        assert!(format!("{err:?}").contains("grew"), "{err:?}");

        // Shrinking between open/stat and streaming read must also fail.
        let (file, len) = open_regular_file_nofollow(&path).unwrap();
        std::fs::write(&path, b"short").unwrap();
        let items = vec![BackupItem {
            name: "ebp.sqlite3".into(),
            source: BackupSource::File {
                file,
                len,
                _scratch: None,
            },
        }];
        assert!(seal_items_with_params(items, PW, MIN_ITERATIONS, [1u8; 16], [2u8; 12]).is_err());

        #[cfg(unix)]
        {
            let link = dir.join("symlink.sqlite3");
            std::os::unix::fs::symlink(&path, &link).unwrap();
            assert!(open_regular_file_nofollow(&link).is_err());
        }

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn sqlite_filename_helpers_and_inspect_entry_cap_boundaries() {
        for ok in ["wallet.sqlite", "EBP.SQLITE3", "state.db", "STATE.DB"] {
            assert!(is_sqlite_name(ok), "{ok} should be recognised as SQLite");
        }
        for bad in ["wallet.txt", "wallet.sqlite-wal", "db", "backup.ebp"] {
            assert!(!is_sqlite_name(bad), "{bad} must not be SQLite");
        }

        for sidecar in [
            "ebp.sqlite3-wal",
            "ebp.sqlite3-shm",
            "ebp.sqlite3-journal",
            "EBP.SQLITE3-JOURNAL",
        ] {
            assert!(
                is_sqlite_sidecar(sidecar),
                "{sidecar} should be recognised as SQLite sidecar"
            );
        }
        for not_sidecar in ["ebp.sqlite3", "wal", "journal.txt"] {
            assert!(
                !is_sqlite_sidecar(not_sidecar),
                "{not_sidecar} must not be SQLite sidecar"
            );
        }

        // Exact MAX_ENTRIES passes inspect_plain; MAX_ENTRIES + 1 and + 2 fail.
        let exact_entries: Vec<Entry> = (0..MAX_ENTRIES)
            .map(|i| Entry {
                name: format!("f{i}"),
                data: Vec::new(),
            })
            .collect();
        let exact_plain = encode(&exact_entries).unwrap();
        assert_eq!(inspect_plain(&exact_plain).unwrap().len(), MAX_ENTRIES);

        for extra in [1usize, 2] {
            let count = MAX_ENTRIES + extra;
            let mut raw = Vec::new();
            raw.extend_from_slice(&(count as u32).to_be_bytes());
            for i in 0..count {
                let name = format!("f{i}");
                raw.extend_from_slice(&(name.len() as u16).to_be_bytes());
                raw.extend_from_slice(name.as_bytes());
                raw.extend_from_slice(&0u64.to_be_bytes());
            }
            assert!(
                inspect_plain(&raw).is_err(),
                "inspect_plain must reject count={count} (> MAX_ENTRIES)"
            );
        }
    }

    #[tokio::test]
    async fn env_key_keyless_backup_stages_verifies_secrets_and_applies_cleanly() {
        // Build a real EBP DB containing an encrypted store webhook secret
        // encrypted with the process's active `secrets::get()` key.
        let src_dir = tmpdir("env-key-src");
        let src_db_path = src_dir.join("ebp.sqlite3");
        let src_db = crate::db::Db::open(&src_db_path.to_string_lossy()).unwrap();
        let (store, _api_key, wh_secret) = src_db
            .call(|c| {
                let created =
                    crate::store::create(c, "EnvKey Shop", Some("https://shop.example.com/hook"))?;
                crate::settings::set(c, "setup_complete", "true")?;
                c.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")?;
                Ok(created)
            })
            .await
            .unwrap();
        drop(src_db);
        let raw_db = std::fs::read(&src_db_path).unwrap();
        let keyless_entries = vec![Entry {
            name: "ebp.sqlite3".into(),
            data: raw_db.clone(),
        }];

        // 1. Without env_key_configured, a keyless bundle MUST still be refused.
        let dst_dir = tmpdir("env-key-dst");
        let err = stage_restore_with_env_key(&keyless_entries, &dst_dir, false).unwrap_err();
        assert!(
            format!("{err:?}").contains("EBP_KEY_ENCRYPTION_KEY"),
            "{err:?}"
        );

        // 2. With env_key_configured = true, a keyless bundle whose secrets unlock
        //    with the active key stages cleanly (with ENV_KEY_MARKER, no ebp.key).
        let staged = stage_restore_with_env_key(&keyless_entries, &dst_dir, true).unwrap();
        assert_eq!(staged.stores, 1);
        assert!(dst_dir.join(PENDING_DIR).join(ENV_KEY_MARKER).is_file());
        assert!(!dst_dir.join(PENDING_DIR).join("ebp.key").exists());

        // 3. Applying WITHOUT env_key_configured refuses and sets pending aside.
        let live_db = dst_dir.join("ebp.sqlite3");
        let err =
            apply_pending_restore_with_env_key(&live_db.to_string_lossy(), false).unwrap_err();
        assert!(err.contains("EBP_KEY_ENCRYPTION_KEY"), "{err}");
        assert!(!live_db.exists());

        // 4. Re-stage and apply WITH env_key_configured = true: succeeds, installs
        //    ebp.sqlite3, never writes ebp.key, and the encrypted webhook secret
        //    decrypts back to the exact original plaintext.
        stage_restore_with_env_key(&keyless_entries, &dst_dir, true).unwrap();
        let msg = apply_pending_restore_with_env_key(&live_db.to_string_lossy(), true)
            .unwrap()
            .expect("should apply");
        assert!(msg.contains("EBP_KEY_ENCRYPTION_KEY"), "{msg}");
        assert!(live_db.is_file());
        assert!(!dst_dir.join("ebp.key").exists());
        let restored_db = crate::db::Db::open(&live_db.to_string_lossy()).unwrap();
        let store_id = store.id.clone();
        let loaded_store = restored_db
            .call(move |c| crate::store::get(c, &store_id))
            .await
            .unwrap()
            .expect("restored store");
        let decrypted = crate::secrets::get()
            .decrypt(
                loaded_store
                    .webhook_secret
                    .as_deref()
                    .expect("restored encrypted webhook secret"),
                &loaded_store.id,
            )
            .unwrap();
        assert_eq!(decrypted, wh_secret.expect("original webhook secret"));

        // 5. A bundle with a *different* ebp.key is refused on an env-key server,
        //    while a bundle whose ebp.key matches the active env key is accepted.
        let other_key = "b".repeat(64);
        let active_key = crate::secrets::get().key_hex();
        let different_key = if other_key == active_key {
            "c".repeat(64)
        } else {
            other_key
        };
        let dst_mismatch = tmpdir("env-key-mismatch");
        let mismatch_entries = vec![
            Entry {
                name: "ebp.sqlite3".into(),
                data: raw_db.clone(),
            },
            Entry {
                name: "ebp.key".into(),
                data: different_key.into_bytes(),
            },
        ];
        assert!(
            stage_restore_with_env_key(&mismatch_entries, &dst_mismatch, true).is_err(),
            "mismatched ebp.key must be refused when EBP_KEY_ENCRYPTION_KEY is set"
        );
        let matching_entries = vec![
            Entry {
                name: "ebp.sqlite3".into(),
                data: raw_db.clone(),
            },
            Entry {
                name: "ebp.key".into(),
                data: active_key.into_bytes(),
            },
        ];
        stage_restore_with_env_key(&matching_entries, &dst_mismatch, true).unwrap();
        assert!(!dst_mismatch.join(PENDING_DIR).join("ebp.key").exists());
        assert!(dst_mismatch
            .join(PENDING_DIR)
            .join(ENV_KEY_MARKER)
            .is_file());

        // 6. A keyless bundle whose DB contains a secret encrypted with a WRONG key
        //    is rejected immediately at staging time (before restart).
        let bad_dir = tmpdir("env-key-wrong-secret");
        let bad_db_path = bad_dir.join("ebp.sqlite3");
        let bad_db = crate::db::Db::open(&bad_db_path.to_string_lossy()).unwrap();
        bad_db
            .call(|c| {
                let (s, _, _) = crate::store::create(c, "WrongKey Shop", None)?;
                c.execute(
                    "UPDATE stores SET webhook_secret = 'enc:v1:deadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeef' WHERE id = ?1",
                    [&s.id],
                )?;
                c.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")?;
                Ok(())
            })
            .await
            .unwrap();
        drop(bad_db);
        let bad_raw = std::fs::read(&bad_db_path).unwrap();
        let bad_entries = vec![Entry {
            name: "ebp.sqlite3".into(),
            data: bad_raw,
        }];
        let err = stage_restore_with_env_key(&bad_entries, &bad_dir, true).unwrap_err();
        assert!(
            format!("{err:?}").contains("could not unlock the secrets"),
            "{err:?}"
        );
        assert!(!bad_dir.join(PENDING_DIR).exists());

        for d in [src_dir, dst_dir, dst_mismatch, bad_dir] {
            let _ = std::fs::remove_dir_all(d);
        }
    }
}
