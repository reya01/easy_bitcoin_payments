//! The shop's own look on the checkout page: an optional logo and an accent colour.
//!
//! The owner sets them on the Settings tab. The logo is stored in `settings` (hex), at most
//! 500 KB, and must really be a PNG, JPEG or WebP picture: the server reads the file's first bytes
//! and ignores what the browser says it is. SVG is refused (it can carry scripts). The picture is
//! served from this server (`/brand/logo`), so the checkout page loads nothing from anywhere else.
//! Nothing here touches money.

use rusqlite::{params, Connection};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::error::AppError;
use crate::settings;

const LOGO_KEY: &str = "brand_logo_hex";
const ACCENT_KEY: &str = "brand_accent";
/// The largest logo accepted, in bytes.
pub const MAX_LOGO_BYTES: usize = 500 * 1024;
/// The longest store name accepted from Settings (characters).
pub const MAX_STORE_NAME_LEN: usize = 80;

/// What a picture really is, from its first bytes. Only PNG, JPEG and WebP.
pub fn logo_type(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        Some("image/png")
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("image/jpeg")
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

/// Check an uploaded logo; returns its type.
pub fn check_logo(bytes: &[u8]) -> Result<&'static str, AppError> {
    if bytes.is_empty() {
        return Err(AppError::BadRequest("Choose a picture first.".into()));
    }
    if bytes.len() > MAX_LOGO_BYTES {
        return Err(AppError::BadRequest(
            "That picture is too big. Use one under 500 KB (a PNG, JPEG or WebP picture of your logo)."
                .into(),
        ));
    }
    logo_type(bytes).ok_or_else(|| AppError::BadRequest("Use a PNG, JPEG or WebP picture.".into()))
}

/// Strip metadata (EXIF/GPS, XMP, ICC profiles, comments, text chunks,
/// thumbnails) and trailing polyglot bytes from PNG, JPEG, and WebP logos in
/// pure Rust before storing them. Refuses malformed/truncated uploads rather
/// than storing unstripped raw bytes.
pub fn sanitize_logo(bytes: &[u8]) -> Result<Vec<u8>, AppError> {
    let kind = check_logo(bytes)?;
    let cleaned = match kind {
        "image/png" => strip_png_metadata(bytes),
        "image/jpeg" => strip_jpeg_metadata(bytes),
        "image/webp" => strip_webp_metadata(bytes),
        _ => None,
    }
    .filter(|out| out.len() <= MAX_LOGO_BYTES);
    cleaned.ok_or_else(|| {
        AppError::BadRequest(
            "That picture looks damaged — please export it again as PNG, JPEG or WebP.".into(),
        )
    })
}

/// Compile-time IEEE 802.3 CRC-32 lookup table (polynomial `0xEDB8_8320`).
const CRC32_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut i = 0usize;
    while i < 256 {
        let mut crc = i as u32;
        let mut bit = 0;
        while bit < 8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
};

/// Standard IEEE 802.3 CRC-32 used by PNG chunks (ISO/IEC 15948).
fn crc32(bytes: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for &b in bytes {
        let idx = ((crc ^ u32::from(b)) & 0xFF) as usize;
        crc = (crc >> 8) ^ CRC32_TABLE[idx];
    }
    !crc
}

/// Strictly validate and sanitize a PNG upload:
/// - Requires `IHDR` as the very first chunk (13 bytes, non-zero width & height)
///   with no duplicates, at least one non-empty `IDAT`, and a 0-byte `IEND`.
/// - Keeps only safe rendering chunks (`IHDR`, `PLTE`, `tRNS`, `gAMA`, `cHRM`,
///   `sRGB`, `IDAT`, `IEND`), dropping metadata (`eXIf`, `tEXt`, `zTXt`, `iTXt`,
///   `tIME`, `iCCP`, etc.) and any trailing bytes past `IEND`.
/// - Enforces spec chunk lengths and verifies IEEE CRC-32 on every kept chunk.
fn strip_png_metadata(bytes: &[u8]) -> Option<Vec<u8>> {
    const SIG: &[u8; 8] = &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    if !bytes.starts_with(SIG) || bytes.len() < 8 + 12 {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len());
    out.extend_from_slice(SIG);
    let mut pos = 8usize;
    let mut saw_ihdr = false;
    let mut saw_idat = false;
    let mut saw_iend = false;

    while pos < bytes.len() {
        let len_bytes: [u8; 4] = bytes.get(pos..pos.checked_add(4)?)?.try_into().ok()?;
        let data_len_u32 = u32::from_be_bytes(len_bytes);
        if data_len_u32 > 0x7FFF_FFFF {
            return None;
        }
        let data_len = data_len_u32 as usize;
        let kind: [u8; 4] = bytes
            .get(pos.checked_add(4)?..pos.checked_add(8)?)?
            .try_into()
            .ok()?;
        let data_start = pos.checked_add(8)?;
        let data_end = data_start.checked_add(data_len)?;
        let chunk_end = data_end.checked_add(4)?;
        let chunk = bytes.get(pos..chunk_end)?;
        let data = &bytes[data_start..data_end];
        let stored_crc = u32::from_be_bytes(bytes[data_end..chunk_end].try_into().ok()?);

        // PNG spec §5.6: IHDR must be the very first chunk and appear once.
        if pos == 8 {
            if &kind != b"IHDR" {
                return None;
            }
            if data_len != 13 {
                return None;
            }
            let width = u32::from_be_bytes(data[0..4].try_into().ok()?);
            let height = u32::from_be_bytes(data[4..8].try_into().ok()?);
            if width == 0 || height == 0 {
                return None;
            }
            saw_ihdr = true;
        } else if &kind == b"IHDR" {
            return None;
        }

        let keep = match &kind {
            b"IHDR" => true,
            b"PLTE" => {
                if data_len == 0 || data_len > 768 || data_len % 3 != 0 {
                    return None;
                }
                true
            }
            b"tRNS" => {
                if data_len == 0 || data_len > 256 {
                    return None;
                }
                true
            }
            b"gAMA" => {
                if data_len != 4 {
                    return None;
                }
                true
            }
            b"sRGB" => {
                if data_len != 1 {
                    return None;
                }
                true
            }
            b"cHRM" => {
                if data_len != 32 {
                    return None;
                }
                true
            }
            b"IDAT" => {
                if data_len > 0 {
                    saw_idat = true;
                }
                true
            }
            b"IEND" => {
                if data_len != 0 {
                    return None;
                }
                true
            }
            _ => false,
        };

        if keep {
            let computed = crc32(&bytes[pos + 4..data_end]);
            if stored_crc != computed {
                return None;
            }
            out.extend_from_slice(chunk);
        }
        pos = chunk_end;
        if &kind == b"IEND" {
            saw_iend = true;
            break;
        }
    }

    (saw_ihdr && saw_idat && saw_iend).then_some(out)
}

/// Strictly validate and sanitize a JPEG upload using a marker allowlist:
/// - Keeps `SOI`, thumbnail-free 14-byte `APP0` (`JFIF\0`), 12-byte `APP14`
///   (`Adobe\0` color transform), `SOF0..=SOF3`, `DHT`, `DQT`, `DNL`, `DRI`,
///   `SOS` + entropy-coded scan data (with `0xFF 0x00` stuffing and `RSTn`),
///   and `EOI`.
/// - Drops `APP1..=APP13`, `APP15`, `COM`, non-JFIF `APP0` (`JFXX`), embedded
///   JFIF thumbnails, non-Adobe `APP14`, and any trailing bytes past `EOI`.
/// - Rejects unknown/reserved markers and requires at least one frame (`SOF`)
///   and one scan (`SOS`) before `EOI`.
fn strip_jpeg_metadata(bytes: &[u8]) -> Option<Vec<u8>> {
    if bytes.len() < 4 || bytes[0] != 0xFF || bytes[1] != 0xD8 {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len());
    out.extend_from_slice(&[0xFF, 0xD8]);
    let mut pos = 2usize;
    let mut saw_sof = false;
    let mut saw_sos = false;

    while pos < bytes.len() {
        if bytes[pos] != 0xFF {
            return None;
        }
        while pos < bytes.len() && bytes[pos] == 0xFF {
            pos += 1;
        }
        let marker = *bytes.get(pos)?;
        pos += 1;

        // EOI: stop immediately so trailing polyglot bytes are discarded.
        if marker == 0xD9 {
            if !saw_sof || !saw_sos {
                return None;
            }
            out.extend_from_slice(&[0xFF, 0xD9]);
            return Some(out);
        }
        // Refuse stray standalone markers (SOI, RSTn, TEM) outside scan data.
        if matches!(marker, 0xD0..=0xD8 | 0x01) {
            return None;
        }

        let seg_len_bytes: [u8; 2] = bytes.get(pos..pos.checked_add(2)?)?.try_into().ok()?;
        let seg_len = u16::from_be_bytes(seg_len_bytes) as usize;
        if seg_len < 2 {
            return None;
        }
        let seg_end = pos.checked_add(seg_len)?;
        let seg_body = bytes.get(pos..seg_end)?;
        let payload = &seg_body[2..];

        match marker {
            // Strip APP1..APP13 (EXIF/GPS/XMP/IPTC/ICC), APP15, and COM.
            0xE1..=0xED | 0xEF | 0xFE => {}
            // APP0: keep only a clean 14-byte JFIF header with thumbnail zeroed/stripped.
            0xE0 => {
                if payload.len() >= 14 && payload.starts_with(b"JFIF\0") {
                    let mut jfif = [0u8; 14];
                    jfif.copy_from_slice(&payload[..14]);
                    jfif[12] = 0; // Xthumbnail = 0
                    jfif[13] = 0; // Ythumbnail = 0
                    out.extend_from_slice(&[0xFF, 0xE0, 0x00, 0x10]);
                    out.extend_from_slice(&jfif);
                }
            }
            // APP14: preserve Adobe color-transform header (CMYK/YCCK/RGB logos).
            0xEE => {
                if payload.len() == 12 && payload.starts_with(b"Adobe\0") {
                    out.extend_from_slice(&[0xFF, 0xEE]);
                    out.extend_from_slice(seg_body);
                }
            }
            // Frame headers (SOF0..=SOF3): require non-zero width & height.
            0xC0..=0xC3 => {
                if payload.len() < 6 {
                    return None;
                }
                let height = u16::from_be_bytes([payload[1], payload[2]]);
                let width = u16::from_be_bytes([payload[3], payload[4]]);
                if height == 0 || width == 0 {
                    return None;
                }
                saw_sof = true;
                out.extend_from_slice(&[0xFF, marker]);
                out.extend_from_slice(seg_body);
            }
            // Quantization / Huffman tables, line count, restart interval.
            0xC4 | 0xDB | 0xDC | 0xDD => {
                out.extend_from_slice(&[0xFF, marker]);
                out.extend_from_slice(seg_body);
            }
            // SOS (Start of Scan): requires a prior SOF and scans entropy data.
            0xDA => {
                if !saw_sof || payload.len() < 4 {
                    return None;
                }
                saw_sos = true;
                out.extend_from_slice(&[0xFF, marker]);
                out.extend_from_slice(seg_body);
                pos = seg_end;

                let scan_start = pos;
                while pos < bytes.len() {
                    if bytes[pos] == 0xFF {
                        // ITU-T T.81 §B.1.1.2 allows consecutive 0xFF fill bytes before a marker.
                        let mut mpos = pos + 1;
                        while mpos < bytes.len() && bytes[mpos] == 0xFF {
                            mpos += 1;
                        }
                        let next = *bytes.get(mpos)?;
                        if next == 0x00 || matches!(next, 0xD0..=0xD7) {
                            pos = mpos + 1;
                            continue;
                        }
                        break;
                    }
                    pos += 1;
                }
                out.extend_from_slice(bytes.get(scan_start..pos)?);
                continue;
            }
            // Fail closed on unknown or reserved JPEG markers.
            _ => return None,
        }
        pos = seg_end;
    }
    None
}

/// Verify a VP8 lossy WebP bitstream starts with a valid RFC 6386 keyframe
/// header (`frame_tag` bit 0 == 0 and 3-byte sync code `0x9D 0x01 0x2A`).
fn valid_vp8_frame(data: &[u8]) -> bool {
    data.len() >= 10 && (data[0] & 1) == 0 && data[3..6] == [0x9D, 0x01, 0x2A]
}

/// Strictly parse and sanitize nested sub-chunks inside a WebP `ANMF` chunk
/// (16-byte frame header followed by RIFF sub-chunks). Keeps only `ALPH`,
/// `VP8 `, and `VP8L`, stripping any nested metadata (`EXIF`, `XMP `, `ICCP`,
/// unknown chunks) and requiring at least one valid frame image sub-chunk.
fn sanitize_anmf_chunk(chunk_data: &[u8]) -> Option<Vec<u8>> {
    if chunk_data.len() < 16 {
        return None;
    }
    let mut sub_payload = Vec::with_capacity(chunk_data.len() - 16);
    let mut pos = 16usize;
    let mut saw_frame_image = false;

    while pos < chunk_data.len() {
        let fourcc: [u8; 4] = chunk_data.get(pos..pos.checked_add(4)?)?.try_into().ok()?;
        let sub_len =
            u32::from_le_bytes(chunk_data.get(pos + 4..pos + 8)?.try_into().ok()?) as usize;
        let raw_end = pos.checked_add(8)?.checked_add(sub_len)?;
        if raw_end > chunk_data.len() {
            return None;
        }
        let is_odd = (sub_len & 1) == 1;
        let next_pos = if is_odd && raw_end < chunk_data.len() {
            raw_end + 1
        } else {
            raw_end
        };
        let sub_data = &chunk_data[pos + 8..raw_end];
        match &fourcc {
            b"ALPH" => {
                if sub_len == 0 {
                    return None;
                }
                sub_payload.extend_from_slice(&chunk_data[pos..raw_end]);
                if is_odd {
                    sub_payload.push(0);
                }
            }
            b"VP8 " => {
                if !valid_vp8_frame(sub_data) {
                    return None;
                }
                saw_frame_image = true;
                sub_payload.extend_from_slice(&chunk_data[pos..raw_end]);
                if is_odd {
                    sub_payload.push(0);
                }
            }
            b"VP8L" => {
                if sub_len < 5 || sub_data.first() != Some(&0x2F) {
                    return None;
                }
                saw_frame_image = true;
                sub_payload.extend_from_slice(&chunk_data[pos..raw_end]);
                if is_odd {
                    sub_payload.push(0);
                }
            }
            _ => {}
        }
        pos = next_pos;
    }

    if !saw_frame_image {
        return None;
    }
    let new_len = u32::try_from(16usize.checked_add(sub_payload.len())?).ok()?;
    let mut out = Vec::with_capacity(8 + 16 + sub_payload.len() + 1);
    out.extend_from_slice(b"ANMF");
    out.extend_from_slice(&new_len.to_le_bytes());
    out.extend_from_slice(&chunk_data[..16]);
    out.extend_from_slice(&sub_payload);
    if (new_len & 1) == 1 {
        out.push(0);
    }
    Some(out)
}

/// Strictly validate and sanitize a WebP upload using a chunk allowlist:
/// - Keeps only `VP8X` (only as the first chunk at offset 12, exact 10-byte
///   payload, clearing EXIF/XMP/ICCP flag bits), `ANIM`, `ANMF`, `ALPH`,
///   `VP8 ` (verifying the RFC 6386 keyframe sync code), and `VP8L`
///   (validating the `0x2F` signature byte).
/// - Drops `EXIF`, `XMP `, `ICCP`, and all unknown chunks (`JUNK`, `INFO`, etc.),
///   including nested metadata inside `ANMF` frames.
/// - Accepts a valid odd-sized final chunk (emitting an even-aligned pad byte)
///   and discards any trailing bytes past the RIFF container.
fn strip_webp_metadata(bytes: &[u8]) -> Option<Vec<u8>> {
    if bytes.len() < 20 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WEBP" {
        return None;
    }
    let riff_size = u32::from_le_bytes(bytes[4..8].try_into().ok()?) as usize;
    let container_end = 8usize.checked_add(riff_size)?;
    if container_end > bytes.len() || container_end < 12 {
        return None;
    }

    let mut payload = Vec::with_capacity(container_end.saturating_sub(12));
    let mut pos = 12usize;
    let mut saw_vp8x = false;
    let mut saw_anim = false;
    let mut saw_image = false;

    while pos < container_end {
        let fourcc: [u8; 4] = bytes.get(pos..pos.checked_add(4)?)?.try_into().ok()?;
        let chunk_len = u32::from_le_bytes(bytes.get(pos + 4..pos + 8)?.try_into().ok()?) as usize;
        let raw_end = pos.checked_add(8)?.checked_add(chunk_len)?;
        if raw_end > container_end {
            return None;
        }
        let is_odd = (chunk_len & 1) == 1;
        let next_pos = if is_odd && raw_end < container_end {
            raw_end + 1
        } else {
            raw_end
        };

        let chunk_data = &bytes[pos + 8..raw_end];
        match &fourcc {
            b"VP8X" => {
                if pos != 12 || chunk_len != 10 {
                    return None;
                }
                saw_vp8x = true;
                let mut chunk = bytes[pos..raw_end].to_vec();
                // Clear ICCP (0x20), EXIF (0x08), and XMP (0x04) feature flags.
                chunk[8] &= !(0x20 | 0x08 | 0x04);
                payload.extend_from_slice(&chunk);
            }
            b"ANIM" => {
                if !saw_vp8x || chunk_len != 6 {
                    return None;
                }
                saw_anim = true;
                payload.extend_from_slice(&bytes[pos..raw_end]);
            }
            b"ANMF" => {
                if !saw_vp8x || !saw_anim {
                    return None;
                }
                let cleaned_anmf = sanitize_anmf_chunk(chunk_data)?;
                saw_image = true;
                payload.extend_from_slice(&cleaned_anmf);
            }
            b"ALPH" => {
                if chunk_len == 0 {
                    return None;
                }
                payload.extend_from_slice(&bytes[pos..raw_end]);
                if is_odd {
                    payload.push(0);
                }
            }
            b"VP8 " => {
                if !valid_vp8_frame(chunk_data) {
                    return None;
                }
                saw_image = true;
                payload.extend_from_slice(&bytes[pos..raw_end]);
                if is_odd {
                    payload.push(0);
                }
            }
            b"VP8L" => {
                if chunk_len < 5 || chunk_data.first() != Some(&0x2F) {
                    return None;
                }
                saw_image = true;
                payload.extend_from_slice(&bytes[pos..raw_end]);
                if is_odd {
                    payload.push(0);
                }
            }
            // Drop EXIF, XMP, ICCP, JUNK, INFO, C2PA, and any unknown chunk.
            _ => {}
        }
        pos = next_pos;
    }

    if !saw_image {
        return None;
    }
    let new_riff_size = u32::try_from(4usize.checked_add(payload.len())?).ok()?;
    let mut out = Vec::with_capacity(12 + payload.len());
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&new_riff_size.to_le_bytes());
    out.extend_from_slice(b"WEBP");
    out.extend_from_slice(&payload);
    Some(out)
}

const LOGO_VERSION_KEY: &str = "brand_logo_version";

pub(crate) fn store_sanitized_logo_hex(
    conn: &Connection,
    hex_body: &str,
    version: &str,
) -> Result<(), AppError> {
    let tx = conn.unchecked_transaction()?;
    settings::set(&tx, LOGO_KEY, hex_body)?;
    settings::set(&tx, LOGO_VERSION_KEY, version)?;
    tx.commit()?;
    Ok(())
}

pub fn set_logo(conn: &Connection, bytes: &[u8]) -> Result<(), AppError> {
    let cleaned = sanitize_logo(bytes)?;
    let ver = logo_version(&cleaned);
    let hex_body = hex::encode(&cleaned);
    store_sanitized_logo_hex(conn, &hex_body, &ver)
}

pub fn clear_logo(conn: &Connection) -> Result<(), AppError> {
    let tx = conn.unchecked_transaction()?;
    settings::set(&tx, LOGO_KEY, "")?;
    settings::set(&tx, LOGO_VERSION_KEY, "")?;
    tx.commit()?;
    Ok(())
}

/// The stored logo and its type, if there is one (checked again on the way out).
pub fn logo(conn: &Connection) -> Result<Option<(&'static str, Vec<u8>)>, AppError> {
    let Some(h) = settings::get(conn, LOGO_KEY)?.filter(|h| !h.is_empty()) else {
        return Ok(None);
    };
    let Ok(bytes) = hex::decode(h) else {
        return Ok(None);
    };
    Ok(logo_type(&bytes).map(|t| (t, bytes)))
}

/// Fast URL helper for the logo: reads the cached 12-char fingerprint without
/// fetching, hex-decoding, and hashing up to 1 MB inside the SQLite mutex on
/// every public checkout/Pay Page load. Lazily backfills upgraded databases.
fn logo_url(conn: &Connection) -> Result<Option<String>, AppError> {
    if let Some(cached) = settings::get(conn, LOGO_VERSION_KEY)? {
        if cached.is_empty() {
            return Ok(None);
        }
        return Ok(Some(format!("/brand/logo?v={cached}")));
    }
    match logo(conn)? {
        Some((_, b)) => {
            let ver = logo_version(&b);
            let _ = settings::set(conn, LOGO_VERSION_KEY, &ver);
            Ok(Some(format!("/brand/logo?v={ver}")))
        }
        None => {
            let _ = settings::set(conn, LOGO_VERSION_KEY, "");
            Ok(None)
        }
    }
}

/// A short fingerprint of the picture, so a new logo gets a new address and no old copy is shown.
pub fn logo_version(bytes: &[u8]) -> String {
    hex::encode(&Sha256::digest(bytes)[..6])
}

/// A plain colour code like `#1a7f5a` (lower case), or nothing.
pub fn valid_accent(s: &str) -> Option<String> {
    let s = s.trim();
    let hex = s.strip_prefix('#')?;
    (hex.len() == 6 && hex.chars().all(|c| c.is_ascii_hexdigit())).then(|| s.to_ascii_lowercase())
}

/// Set the accent colour, or go back to the standard orange with `None`.
pub fn set_accent(conn: &Connection, accent: Option<&str>) -> Result<(), AppError> {
    match accent.map(str::trim).filter(|a| !a.is_empty()) {
        None => settings::set(conn, ACCENT_KEY, ""),
        Some(a) => {
            let a = valid_accent(a)
                .ok_or_else(|| AppError::BadRequest("Use a colour code like #1a7f5a.".into()))?;
            settings::set(conn, ACCENT_KEY, &a)
        }
    }
}

pub fn accent(conn: &Connection) -> Result<Option<String>, AppError> {
    Ok(settings::get(conn, ACCENT_KEY)?.and_then(|a| valid_accent(&a)))
}

/// Simple perceived brightness (0.0 = black, 1.0 = white) of a `#rrggbb` colour.
fn luminance(accent: &str) -> Option<f64> {
    let hex = accent.strip_prefix('#')?;
    if hex.len() != 6 {
        return None;
    }
    let r = u8::from_str_radix(&hex[0..2], 16).ok()? as f64;
    let g = u8::from_str_radix(&hex[2..4], 16).ok()? as f64;
    let b = u8::from_str_radix(&hex[4..6], 16).ok()? as f64;
    Some((0.2126 * r + 0.7152 * g + 0.0722 * b) / 255.0)
}

/// WCAG 2.1 relative luminance of a `#rrggbb` colour.
fn wcag_luminance(accent: &str) -> Option<f64> {
    let hex = accent.strip_prefix('#')?;
    if hex.len() != 6 {
        return None;
    }
    let lin = |byte: u8| {
        let c = byte as f64 / 255.0;
        if c <= 0.03928 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    let r = lin(u8::from_str_radix(&hex[0..2], 16).ok()?);
    let g = lin(u8::from_str_radix(&hex[2..4], 16).ok()?);
    let b = lin(u8::from_str_radix(&hex[4..6], 16).ok()?);
    Some(0.2126 * r + 0.7152 * g + 0.0722 * b)
}

/// Readable button text colour for a `#rrggbb` accent colour, chosen by higher
/// WCAG 2.1 contrast ratio between `#ffffff` and `#1d1530`.
pub fn on_accent(accent: &str) -> &'static str {
    const WHITE_L: f64 = 1.0;
    let dark_l = wcag_luminance("#1d1530").unwrap_or(0.010_109_418_588_405_47);
    match wcag_luminance(accent) {
        Some(l) => {
            let vs_white = (WHITE_L + 0.05) / (l + 0.05);
            let vs_dark = (l + 0.05) / (dark_l + 0.05);
            if vs_white >= vs_dark {
                "#ffffff"
            } else {
                "#1d1530"
            }
        }
        None => "#1d1530",
    }
}

/// True when a colour is so light it can look faint against white cards.
pub fn is_very_light(accent: &str) -> bool {
    luminance(accent).is_some_and(|l| l > 0.88)
}

/// What the checkout page is told.
pub fn view(conn: &Connection) -> Result<Value, AppError> {
    let acc = accent(conn)?;
    let logo = logo_url(conn)?;
    let on = acc.as_deref().map(on_accent);
    Ok(json!({ "accent": acc, "logo": logo, "on_accent": on }))
}

/// Validate and normalise a shop name edited from Settings.
/// Rejects blank names and names longer than `MAX_STORE_NAME_LEN` characters,
/// and strips control characters (collapsing whitespace runs to single spaces).
pub fn clean_store_name(raw: &str) -> Result<String, AppError> {
    let cleaned: String = raw
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if cleaned.is_empty() {
        return Err(AppError::BadRequest("Enter a name for your shop.".into()));
    }
    if cleaned.chars().count() > MAX_STORE_NAME_LEN {
        return Err(AppError::BadRequest(format!(
            "Keep your shop name under {MAX_STORE_NAME_LEN} characters."
        )));
    }
    Ok(cleaned)
}

/// Rename the oldest store (single-store admin model).
pub fn set_store_name(conn: &Connection, raw: &str) -> Result<String, AppError> {
    let cleaned = clean_store_name(raw)?;
    let Some(store) = crate::store::first(conn)? else {
        return Err(AppError::NotFound);
    };
    conn.execute(
        "UPDATE stores SET name = ?1 WHERE id = ?2",
        params![cleaned, store.id],
    )?;
    Ok(cleaned)
}

/// What the Settings tab is told (adds contrast info and the shop's name for the live preview).
pub fn admin_view(conn: &Connection) -> Result<Value, AppError> {
    let store_name: Option<String> = conn
        .query_row(
            "SELECT name FROM stores ORDER BY created_at LIMIT 1",
            [],
            |r| r.get(0),
        )
        .ok();
    admin_view_for_store(conn, store_name.as_deref())
}

/// Same as [`admin_view`], reusing an already-loaded primary store name.
pub fn admin_view_for_store(
    conn: &Connection,
    store_name: Option<&str>,
) -> Result<Value, AppError> {
    let acc = accent(conn)?;
    let logo = logo_url(conn)?;
    let eff = acc.as_deref().unwrap_or("#ff8a00");
    Ok(json!({
        "accent": acc,
        "logo": logo,
        "on_accent": on_accent(eff),
        "very_light": is_very_light(eff),
        "store_name": store_name,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    const PNG: &[u8] = &[
        0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 13, b'I', b'H', b'D', b'R', 0, 0,
        0, 1, 0, 0, 0, 1, 8, 6, 0, 0, 0, 0x1F, 0x15, 0xC4, 0x89, 0, 0, 0, 10, b'I', b'D', b'A',
        b'T', 0x78, 0x9C, 0x63, 0x00, 0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4,
        0, 0, 0, 0, b'I', b'E', b'N', b'D', 0xAE, 0x42, 0x60, 0x82,
    ];

    #[test]
    fn only_real_png_jpeg_and_webp_pictures_are_taken() {
        assert_eq!(logo_type(PNG), Some("image/png"));
        assert_eq!(logo_type(&[0xFF, 0xD8, 0xFF, 0xE0, 0]), Some("image/jpeg"));
        assert_eq!(logo_type(b"RIFF\x10\0\0\0WEBPVP8 "), Some("image/webp"));
        assert_eq!(
            logo_type(b"<svg xmlns='http://www.w3.org/2000/svg'><script/></svg>"),
            None
        );
        assert_eq!(logo_type(b"GIF89a"), None);
        assert_eq!(logo_type(b"RIFF\x10\0\0\0WAVE"), None);
        assert_eq!(logo_type(b""), None);
        assert!(check_logo(b"").is_err());
        assert!(check_logo(b"<html>").is_err());
        let mut big = PNG.to_vec();
        big.resize(MAX_LOGO_BYTES + 1, 0);
        assert!(check_logo(&big).is_err(), "too big");
        big.truncate(MAX_LOGO_BYTES);
        assert_eq!(check_logo(&big).unwrap(), "image/png");
    }

    #[test]
    fn any_bytes_are_checked_without_a_panic() {
        // A fixed-seed run over random inputs, like the other fuzz tests.
        let mut x: u64 = 0x5eed_b4a1;
        for len in 0..600 {
            let bytes: Vec<u8> = (0..len)
                .map(|_| {
                    x ^= x << 13;
                    x ^= x >> 7;
                    x ^= x << 17;
                    (x & 0xff) as u8
                })
                .collect();
            let _ = check_logo(&bytes);
        }
    }

    #[test]
    fn accent_colours_are_plain_six_digit_codes() {
        assert_eq!(valid_accent("#1A7F5A").as_deref(), Some("#1a7f5a"));
        assert_eq!(valid_accent(" #ff8a00 ").as_deref(), Some("#ff8a00"));
        for bad in [
            "1a7f5a",
            "#fff",
            "#12345g",
            "#1234567",
            "red",
            "#ff8a00;background:url(x)",
            "",
        ] {
            assert_eq!(valid_accent(bad), None, "{bad}");
        }
    }

    #[test]
    fn the_logo_and_colour_are_stored_shown_and_removed() {
        let c = Connection::open_in_memory().unwrap();
        assert_eq!(
            view(&c).unwrap(),
            json!({"accent": null, "logo": null, "on_accent": null})
        );
        set_logo(&c, PNG).unwrap();
        set_accent(&c, Some("#1A7F5A")).unwrap();
        let v = view(&c).unwrap();
        assert_eq!(v["accent"], "#1a7f5a");
        assert_eq!(v["on_accent"], "#ffffff");
        assert_eq!(v["logo"], format!("/brand/logo?v={}", logo_version(PNG)));
        assert_eq!(logo(&c).unwrap(), Some(("image/png", PNG.to_vec())));
        assert!(
            set_logo(&c, b"<svg/>").is_err(),
            "a refused upload keeps the old logo"
        );
        assert_eq!(logo(&c).unwrap().unwrap().1, PNG.to_vec());
        assert!(set_accent(&c, Some("blue")).is_err());
        clear_logo(&c).unwrap();
        set_accent(&c, None).unwrap();
        assert_eq!(
            view(&c).unwrap(),
            json!({"accent": null, "logo": null, "on_accent": null})
        );
    }

    #[test]
    fn contrast_and_admin_view_help_the_live_preview() {
        assert_eq!(on_accent("#1a3f8f"), "#ffffff");
        assert_eq!(on_accent("#ff8a00"), "#1d1530");
        assert_eq!(on_accent("#7c7c7c"), "#1d1530");
        assert_eq!(on_accent("#808080"), "#1d1530");
        assert_eq!(on_accent("#8a8a8a"), "#1d1530");
        assert_eq!(on_accent("#1a7f5a"), "#ffffff");
        assert_eq!(on_accent("invalid"), "#1d1530");
        assert!(is_very_light("#f8f9fa"));
        assert!(!is_very_light("#ff8a00"));
        let c = Connection::open_in_memory().unwrap();
        set_accent(&c, Some("#1a3f8f")).unwrap();
        let v = admin_view(&c).unwrap();
        assert_eq!(v["accent"], "#1a3f8f");
        assert_eq!(v["on_accent"], "#ffffff");
        assert_eq!(v["very_light"], false);
    }

    fn png_chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        out.extend_from_slice(kind);
        out.extend_from_slice(data);
        let crc = crc32(&out[4..]);
        out.extend_from_slice(&crc.to_be_bytes());
        out
    }

    fn ihdr_1x1() -> [u8; 13] {
        [0, 0, 0, 1, 0, 0, 0, 1, 8, 6, 0, 0, 0]
    }

    fn jfif_app0(x_thumb: u8, y_thumb: u8, thumb_bytes: &[u8]) -> Vec<u8> {
        let mut payload = vec![
            b'J', b'F', b'I', b'F', 0, 1, 1, 0, 0, 1, 0, 1, x_thumb, y_thumb,
        ];
        payload.extend_from_slice(thumb_bytes);
        let mut seg = vec![0xFF, 0xE0];
        seg.extend_from_slice(&((payload.len() + 2) as u16).to_be_bytes());
        seg.extend_from_slice(&payload);
        seg
    }

    fn sof0_1x1() -> &'static [u8] {
        &[0xFF, 0xC0, 0x00, 0x0B, 8, 0, 1, 0, 1, 1, 1, 0x11, 0]
    }

    fn sos_1comp() -> &'static [u8] {
        &[0xFF, 0xDA, 0x00, 0x08, 1, 1, 0, 0, 63, 0]
    }

    #[test]
    fn png_metadata_and_trailing_polyglot_are_stripped() {
        let mut raw = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        raw.extend(png_chunk(b"IHDR", &ihdr_1x1()));
        raw.extend(png_chunk(b"tEXt", b"Author\0GPS-SECRET-LOCATION"));
        raw.extend(png_chunk(b"eXIf", b"Exif\0\0CAMERA-SERIAL-123"));
        raw.extend(png_chunk(b"iCCP", b"secret-profile\0\0\x78\x9c"));
        raw.extend(png_chunk(b"IDAT", &[1, 2, 3, 4]));
        raw.extend(png_chunk(b"IEND", &[]));
        raw.extend_from_slice(b"<script>alert(1)</script>");

        let cleaned = sanitize_logo(&raw).unwrap();
        assert!(cleaned.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]));
        assert!(cleaned.windows(4).any(|w| w == b"IHDR"));
        assert!(cleaned.windows(4).any(|w| w == b"IDAT"));
        assert!(cleaned.windows(4).any(|w| w == b"IEND"));
        assert!(!cleaned.windows(4).any(|w| w == b"tEXt"));
        assert!(!cleaned.windows(4).any(|w| w == b"eXIf"));
        assert!(!cleaned.windows(4).any(|w| w == b"iCCP"));
        assert!(!cleaned.windows(10).any(|w| w == b"GPS-SECRET"));
        assert!(!cleaned.windows(8).any(|w| w == b"<script>"));
        // Real 1x1 PNG with valid IEEE CRCs passes byte-identical.
        assert_eq!(sanitize_logo(PNG).unwrap(), PNG);
    }

    #[test]
    fn png_rejects_bad_crc_nonzero_iend_duplicate_ihdr_and_missing_idat() {
        // Corrupt CRC on IDAT -> rejected.
        let mut bad_crc = PNG.to_vec();
        let last = bad_crc.len();
        bad_crc[last - 1] ^= 0x01; // flip bit in IEND CRC
        assert!(sanitize_logo(&bad_crc).is_err());

        // Non-zero payload inside IEND -> rejected.
        let mut bad_iend = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        bad_iend.extend(png_chunk(b"IHDR", &ihdr_1x1()));
        bad_iend.extend(png_chunk(b"IDAT", &[1, 2, 3, 4]));
        bad_iend.extend(png_chunk(b"IEND", b"smuggled"));
        assert!(sanitize_logo(&bad_iend).is_err());

        // Duplicate IHDR -> rejected.
        let mut dup_ihdr = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        dup_ihdr.extend(png_chunk(b"IHDR", &ihdr_1x1()));
        dup_ihdr.extend(png_chunk(b"IHDR", &ihdr_1x1()));
        dup_ihdr.extend(png_chunk(b"IDAT", &[1, 2, 3, 4]));
        dup_ihdr.extend(png_chunk(b"IEND", &[]));
        assert!(sanitize_logo(&dup_ihdr).is_err());

        // Missing IDAT -> rejected.
        let mut no_idat = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        no_idat.extend(png_chunk(b"IHDR", &ihdr_1x1()));
        no_idat.extend(png_chunk(b"IEND", &[]));
        assert!(sanitize_logo(&no_idat).is_err());
    }

    #[test]
    fn jpeg_exif_comments_thumbnails_and_trailing_bytes_are_stripped() {
        let mut raw = vec![0xFF, 0xD8];
        // APP0 (JFIF with an embedded thumbnail) — header kept, thumbnail stripped
        raw.extend(jfif_app0(2, 2, b"THUMBNAIL-SECRET"));
        // APP1 (EXIF/GPS) — stripped
        let exif = b"Exif\0\0GPS-LAT-LON";
        raw.extend_from_slice(&[0xFF, 0xE1]);
        raw.extend_from_slice(&((exif.len() + 2) as u16).to_be_bytes());
        raw.extend_from_slice(exif);
        // APP14 (Adobe color transform) — preserved for CMYK/RGB logos
        let adobe = [b'A', b'd', b'o', b'b', b'e', 0, 0, 100, 0, 0, 0, 1];
        raw.extend_from_slice(&[0xFF, 0xEE, 0x00, 0x0E]);
        raw.extend_from_slice(&adobe);
        // COM (comment) — stripped
        let com = b"SECRET-COMMENT";
        raw.extend_from_slice(&[0xFF, 0xFE]);
        raw.extend_from_slice(&((com.len() + 2) as u16).to_be_bytes());
        raw.extend_from_slice(com);
        // SOF0 + SOS + entropy scan (including 0xFF 0xFF fill-byte before RST0) + EOI — kept
        raw.extend_from_slice(sof0_1x1());
        raw.extend_from_slice(sos_1comp());
        raw.extend_from_slice(&[0xAA, 0xFF, 0x00, 0xBB, 0xFF, 0xFF, 0xD0, 0xCC]);
        raw.extend_from_slice(&[0xFF, 0xFF, 0xD9]);
        // Trailing polyglot bytes — stripped
        raw.extend_from_slice(b"<html>polyglot</html>");

        let cleaned = sanitize_logo(&raw).unwrap();
        assert!(cleaned.starts_with(&[0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10]));
        assert!(cleaned.ends_with(&[0xFF, 0xD9]));
        assert!(cleaned.windows(6).any(|w| w == b"Adobe\0"));
        assert!(cleaned.windows(4).any(|w| w == [0xFF, 0xFF, 0xD0, 0xCC]));
        assert!(!cleaned.windows(9).any(|w| w == b"THUMBNAIL"));
        assert!(!cleaned.windows(7).any(|w| w == b"GPS-LAT"));
        assert!(!cleaned.windows(14).any(|w| w == b"SECRET-COMMENT"));
        assert!(!cleaned.windows(8).any(|w| w == b"polyglot"));

        // Empty SOI+EOI and unknown markers must be rejected.
        assert!(sanitize_logo(&[0xFF, 0xD8, 0xFF, 0xD9]).is_err());
        let mut unknown = vec![0xFF, 0xD8, 0xFF, 0xF5, 0x00, 0x04, 1, 2];
        unknown.extend_from_slice(sof0_1x1());
        unknown.extend_from_slice(sos_1comp());
        unknown.extend_from_slice(&[0xAA, 0xFF, 0xD9]);
        assert!(sanitize_logo(&unknown).is_err());
    }

    #[test]
    fn webp_exif_xmp_unknown_chunks_are_stripped_and_odd_final_chunk_accepted() {
        let mut chunks = Vec::new();
        // VP8X chunk (10 bytes payload, ICCP=0x20 | ALPHA=0x10 | EXIF=0x08 | XMP=0x04 = 0x3C)
        chunks.extend_from_slice(b"VP8X");
        chunks.extend_from_slice(&10u32.to_le_bytes());
        chunks.extend_from_slice(&[0x3C, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        // VP8L image chunk (5 bytes, odd length + 1 pad byte)
        chunks.extend_from_slice(b"VP8L");
        chunks.extend_from_slice(&5u32.to_le_bytes());
        chunks.extend_from_slice(&[0x2F, 1, 2, 3, 4, 0]);
        // Unknown JUNK / INFO / ICCP chunks — all stripped by allowlist
        chunks.extend_from_slice(b"JUNK");
        chunks.extend_from_slice(&6u32.to_le_bytes());
        chunks.extend_from_slice(b"SECRET");
        chunks.extend_from_slice(b"ICCP");
        chunks.extend_from_slice(&4u32.to_le_bytes());
        chunks.extend_from_slice(b"ICC!");
        // EXIF chunk (odd length 5 + 1 pad byte)
        chunks.extend_from_slice(b"EXIF");
        chunks.extend_from_slice(&5u32.to_le_bytes());
        chunks.extend_from_slice(b"GPS12\0");
        // XMP chunk
        chunks.extend_from_slice(b"XMP ");
        chunks.extend_from_slice(&4u32.to_le_bytes());
        chunks.extend_from_slice(b"XMP!");

        let mut raw = Vec::new();
        raw.extend_from_slice(b"RIFF");
        raw.extend_from_slice(&((4 + chunks.len()) as u32).to_le_bytes());
        raw.extend_from_slice(b"WEBP");
        raw.extend_from_slice(&chunks);
        raw.extend_from_slice(b"TRAILING-JUNK");

        let cleaned = sanitize_logo(&raw).unwrap();
        assert_eq!(&cleaned[0..4], b"RIFF");
        assert_eq!(&cleaned[8..12], b"WEBP");
        let riff_len = u32::from_le_bytes(cleaned[4..8].try_into().unwrap()) as usize;
        assert_eq!(riff_len + 8, cleaned.len());
        // VP8X flag byte had ICCP|EXIF|XMP cleared, leaving 0x10 (ALPHA).
        assert_eq!(&cleaned[12..16], b"VP8X");
        assert_eq!(cleaned[20], 0x10);
        assert!(!cleaned.windows(4).any(|w| w == b"EXIF"));
        assert!(!cleaned.windows(4).any(|w| w == b"XMP "));
        assert!(!cleaned.windows(4).any(|w| w == b"JUNK"));
        assert!(!cleaned.windows(4).any(|w| w == b"ICCP"));
        assert!(!cleaned.windows(6).any(|w| w == b"SECRET"));
        assert!(!cleaned.windows(8).any(|w| w == b"TRAILING"));

        // Valid odd-sized final VP8L chunk without trailing RIFF pad byte is accepted
        // and emitted even-aligned so it stays idempotent.
        let mut odd_final = Vec::new();
        odd_final.extend_from_slice(b"RIFF");
        odd_final.extend_from_slice(&(4u32 + 8 + 5).to_le_bytes());
        odd_final.extend_from_slice(b"WEBP");
        odd_final.extend_from_slice(b"VP8L");
        odd_final.extend_from_slice(&5u32.to_le_bytes());
        odd_final.extend_from_slice(&[0x2F, 9, 8, 7, 6]);
        let odd_clean = sanitize_logo(&odd_final).unwrap();
        assert_eq!(odd_clean.len() % 2, 0);
        assert_eq!(sanitize_logo(&odd_clean).unwrap(), odd_clean);
    }

    #[test]
    fn malformed_magic_byte_uploads_are_rejected_not_stored_unstripped() {
        let fake_png = [
            0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, b'<', b's', b'c', b'r', b'i', b'p',
            b't', b'>',
        ];
        let fake_jpg = [0xFF, 0xD8, 0xFF, 0xE1, 0x00, 0x10, b'E', b'x', b'i', b'f'];
        let fake_webp = b"RIFF\x20\x00\x00\x00WEBPEXIF\x04\x00\x00\x00GPS!";
        assert!(sanitize_logo(&fake_png).is_err());
        assert!(sanitize_logo(&fake_jpg).is_err());
        assert!(sanitize_logo(fake_webp).is_err());
    }

    #[test]
    fn metadata_strippers_never_panic_on_malformed_inputs() {
        let prefixes: &[&[u8]] = &[
            &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A],
            &[0xFF, 0xD8, 0xFF],
            b"RIFF\x20\x00\x00\x00WEBP",
        ];
        let mut x: u64 = 0xdead_beef_cafe;
        for prefix in prefixes {
            for len in 0..200 {
                let mut buf = prefix.to_vec();
                for _ in 0..len {
                    x ^= x << 13;
                    x ^= x >> 7;
                    x ^= x << 17;
                    buf.push((x & 0xff) as u8);
                }
                if let Ok(res) = sanitize_logo(&buf) {
                    assert!(logo_type(&res).is_some());
                }
            }
        }
    }

    #[test]
    fn fuzz_logo_sanitizer() {
        use crate::fuzz::{cases, Rng};

        let mut valid_jpg = vec![0xFF, 0xD8];
        valid_jpg.extend(jfif_app0(0, 0, &[]));
        valid_jpg.extend_from_slice(&[
            0xFF, 0xE1, 0x00, 0x0A, b'E', b'x', b'i', b'f', 0, 0, b'G', b'P',
        ]);
        valid_jpg.extend_from_slice(sof0_1x1());
        valid_jpg.extend_from_slice(sos_1comp());
        valid_jpg.extend_from_slice(&[0xAA, 0xFF, 0x00, 0xBB, 0xFF, 0xD9]);

        let mut valid_webp = Vec::new();
        valid_webp.extend_from_slice(b"RIFF");
        valid_webp.extend_from_slice(&30u32.to_le_bytes());
        valid_webp.extend_from_slice(b"WEBP");
        valid_webp.extend_from_slice(b"VP8L");
        valid_webp.extend_from_slice(&5u32.to_le_bytes());
        valid_webp.extend_from_slice(&[0x2F, 1, 2, 3, 4, 0]);
        valid_webp.extend_from_slice(b"EXIF");
        valid_webp.extend_from_slice(&4u32.to_le_bytes());
        valid_webp.extend_from_slice(b"GPS!");

        let seeds: &[&[u8]] = &[PNG, &valid_jpg, &valid_webp];

        for case in 0..cases(600) {
            let mut rng = Rng::for_case(0xB4A1_D001, case);
            let input = match rng.below(4) {
                0 => rng.bytes(512),
                1 => {
                    let seed = seeds[rng.below(seeds.len() as u64) as usize];
                    let mut v = rng.mutate(seed);
                    if rng.below(2) == 0 {
                        v.extend_from_slice(b"<script>alert(1)</script>");
                    }
                    v
                }
                2 => {
                    // Valid PNG with random metadata chunks and trailing bytes.
                    let mut raw = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
                    raw.extend(png_chunk(b"IHDR", &ihdr_1x1()));
                    let payload = rng.bytes(64);
                    let meta_kind = match rng.below(4) {
                        0 => b"tEXt",
                        1 => b"zTXt",
                        2 => b"iTXt",
                        _ => b"eXIf",
                    };
                    raw.extend(png_chunk(meta_kind, &payload));
                    raw.extend(png_chunk(b"IDAT", &[1, 2, 3]));
                    raw.extend(png_chunk(b"IEND", &[]));
                    raw.extend(rng.bytes(48));
                    raw
                }
                _ => {
                    // Valid JPEG with random APP1..APP15 / COM segments and fill bytes.
                    let mut raw = vec![0xFF, 0xD8];
                    raw.extend(jfif_app0(0, 0, &[]));
                    let marker = if rng.below(2) == 0 {
                        0xFEu8
                    } else {
                        0xE1u8 + rng.below(15) as u8
                    };
                    let seg = rng.bytes(40);
                    raw.extend_from_slice(&[0xFF, marker]);
                    raw.extend_from_slice(&((seg.len() + 2) as u16).to_be_bytes());
                    raw.extend_from_slice(&seg);
                    raw.extend_from_slice(sof0_1x1());
                    raw.extend_from_slice(sos_1comp());
                    raw.extend_from_slice(&[0x11, 0xFF, 0x00, 0xFF, 0xFF, 0xD0, 0x22]);
                    raw.extend_from_slice(&[0xFF, 0xD9]);
                    raw.extend(rng.bytes(48));
                    raw
                }
            };

            if let Ok(cleaned) = sanitize_logo(&input) {
                assert!(cleaned.len() <= MAX_LOGO_BYTES, "case {case}: oversize");
                let kind = logo_type(&cleaned).expect("sanitized output must remain a valid type");
                // Idempotency: a second pass must accept its own output unchanged.
                assert_eq!(
                    sanitize_logo(&cleaned).unwrap(),
                    cleaned,
                    "case {case}: sanitize_logo not idempotent"
                );
                match kind {
                    "image/png" => {
                        assert!(!cleaned.windows(4).any(|w| w == b"tEXt"), "case {case}");
                        assert!(!cleaned.windows(4).any(|w| w == b"zTXt"), "case {case}");
                        assert!(!cleaned.windows(4).any(|w| w == b"iTXt"), "case {case}");
                        assert!(!cleaned.windows(4).any(|w| w == b"eXIf"), "case {case}");
                        assert!(
                            cleaned.len() >= 12
                                && &cleaned[cleaned.len() - 8..cleaned.len() - 4] == b"IEND",
                            "case {case}: trailing bytes past IEND"
                        );
                    }
                    "image/jpeg" => {
                        assert!(
                            cleaned.ends_with(&[0xFF, 0xD9]),
                            "case {case}: JPEG must end cleanly at EOI"
                        );
                    }
                    "image/webp" => {
                        let riff_len =
                            u32::from_le_bytes(cleaned[4..8].try_into().unwrap()) as usize;
                        assert_eq!(
                            riff_len + 8,
                            cleaned.len(),
                            "case {case}: trailing bytes past WebP RIFF container"
                        );
                    }
                    _ => unreachable!(),
                }
            }
        }
    }

    #[tokio::test]
    async fn store_name_validation_and_rename() {
        assert_eq!(
            clean_store_name("  Joe's\tCoffee \n ").unwrap(),
            "Joe's Coffee"
        );
        assert_eq!(
            clean_store_name(&"a".repeat(MAX_STORE_NAME_LEN))
                .unwrap()
                .len(),
            MAX_STORE_NAME_LEN
        );
        assert!(clean_store_name("").is_err());
        assert!(clean_store_name("   \n\t  ").is_err());
        assert!(clean_store_name(&"a".repeat(MAX_STORE_NAME_LEN + 1)).is_err());

        let db = crate::db::Db::open(":memory:").unwrap();
        db.call(|conn| {
            assert!(matches!(
                set_store_name(conn, "No Store Yet"),
                Err(AppError::NotFound)
            ));
            let (store, _, _) = crate::store::create(conn, "Old Shop", None)?;
            assert_eq!(set_store_name(conn, "  New\nShop  ")?, "New Shop");
            assert_eq!(
                crate::store::get(conn, &store.id)?.unwrap().name,
                "New Shop"
            );
            assert_eq!(admin_view(conn)?["store_name"], "New Shop");
            Ok(())
        })
        .await
        .unwrap();
    }

    #[test]
    fn crc32_table_matches_ieee_vectors_and_bitwise_reference() {
        fn bitwise_crc32(bytes: &[u8]) -> u32 {
            let mut crc: u32 = 0xFFFF_FFFF;
            for &b in bytes {
                crc ^= u32::from(b);
                for _ in 0..8 {
                    let mask = (crc & 1).wrapping_neg();
                    crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
                }
            }
            !crc
        }

        // Standard IEEE 802.3 / ISO 3309 test vectors.
        assert_eq!(crc32(b""), 0x0000_0000);
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        // PNG IEND chunk type has fixed well-known CRC 0xAE426082.
        assert_eq!(crc32(b"IEND"), 0xAE42_6082);

        // Exhaustive check of all single-byte values.
        for b in 0u8..=255 {
            assert_eq!(crc32(&[b]), bitwise_crc32(&[b]), "single byte {b:#04x}");
        }

        // Deterministic pseudo-random buffers of various lengths.
        let mut x: u64 = 0x0123_4567_89ab_cdef;
        for len in [1usize, 7, 16, 63, 64, 255, 1024, 4096] {
            let buf: Vec<u8> = (0..len)
                .map(|_| {
                    x ^= x << 13;
                    x ^= x >> 7;
                    x ^= x << 17;
                    (x & 0xff) as u8
                })
                .collect();
            assert_eq!(crc32(&buf), bitwise_crc32(&buf), "len={len}");
        }
    }

    #[test]
    fn color_luminance_wcag_contrast_and_very_light_boundaries() {
        assert_eq!(luminance("#000000"), Some(0.0));
        assert!((luminance("#ffffff").unwrap() - 1.0).abs() < 1e-12);
        assert!((luminance("#ff0000").unwrap() - 0.2126).abs() < 1e-12);
        assert!((luminance("#00ff00").unwrap() - 0.7152).abs() < 1e-12);
        assert!((luminance("#0000ff").unwrap() - 0.0722).abs() < 1e-12);
        assert_eq!(luminance("invalid"), None);

        assert_eq!(wcag_luminance("#000000"), Some(0.0));
        assert!((wcag_luminance("#ffffff").unwrap() - 1.0).abs() < 1e-12);
        assert!((wcag_luminance("#ff0000").unwrap() - 0.2126).abs() < 1e-12);
        assert!((wcag_luminance("#00ff00").unwrap() - 0.7152).abs() < 1e-12);
        assert!((wcag_luminance("#0000ff").unwrap() - 0.0722).abs() < 1e-12);
        // Linear sRGB branch (10 / 255 = 0.039215... <= 0.03928) vs gamma branch (11 / 255).
        let expected_linear = (10.0 / 255.0) / 12.92;
        assert!((wcag_luminance("#0a0a0a").unwrap() - expected_linear).abs() < 1e-12);
        let expected_gamma = ((11.0 / 255.0 + 0.055) / 1.055_f64).powf(2.4);
        assert!((wcag_luminance("#0b0b0b").unwrap() - expected_gamma).abs() < 1e-12);

        // Contrast crossover around mid-gray and extremes.
        assert_eq!(on_accent("#000000"), "#ffffff");
        assert_eq!(on_accent("#7a7a7a"), "#ffffff");
        assert_eq!(on_accent("#7c7c7c"), "#1d1530");
        assert_eq!(on_accent("#ffffff"), "#1d1530");
        assert_eq!(on_accent("invalid"), "#1d1530");

        // #a9f0e9 has exact luminance 0.88 ((0.2126*169 + 0.7152*240 + 0.0722*233) / 255 == 0.88).
        assert_eq!(luminance("#a9f0e9"), Some(0.88));
        assert!(!is_very_light("#a9f0e9"));
        assert!(is_very_light("#aaf0e9"));
    }

    #[test]
    fn webp_anmf_nested_metadata_and_vp8_sync_are_enforced() {
        let wrap_riff = |chunks: &[u8]| {
            let mut out = Vec::new();
            out.extend_from_slice(b"RIFF");
            out.extend_from_slice(&((4 + chunks.len()) as u32).to_le_bytes());
            out.extend_from_slice(b"WEBP");
            out.extend_from_slice(chunks);
            out
        };

        // Bare ANMF without VP8X + ANIM is rejected.
        let mut bare_anmf = Vec::new();
        bare_anmf.extend_from_slice(b"ANMF");
        bare_anmf.extend_from_slice(&20u32.to_le_bytes());
        bare_anmf.extend_from_slice(&[0u8; 16]);
        bare_anmf.extend_from_slice(b"EVIL");
        assert!(sanitize_logo(&wrap_riff(&bare_anmf)).is_err());

        // Valid animated WebP with nested EXIF inside ANMF keeps VP8L and strips EXIF.
        let mut anmf_body = vec![0u8; 16];
        anmf_body.extend_from_slice(b"VP8L");
        anmf_body.extend_from_slice(&5u32.to_le_bytes());
        anmf_body.extend_from_slice(&[0x2F, 1, 2, 3, 4, 0]);
        anmf_body.extend_from_slice(b"EXIF");
        anmf_body.extend_from_slice(&4u32.to_le_bytes());
        anmf_body.extend_from_slice(b"GPS!");

        let mut anim_chunks = Vec::new();
        anim_chunks.extend_from_slice(b"VP8X");
        anim_chunks.extend_from_slice(&10u32.to_le_bytes());
        anim_chunks.extend_from_slice(&[0x02, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        anim_chunks.extend_from_slice(b"ANIM");
        anim_chunks.extend_from_slice(&6u32.to_le_bytes());
        anim_chunks.extend_from_slice(&[0u8; 6]);
        anim_chunks.extend_from_slice(b"ANMF");
        anim_chunks.extend_from_slice(&(anmf_body.len() as u32).to_le_bytes());
        anim_chunks.extend_from_slice(&anmf_body);

        let cleaned = sanitize_logo(&wrap_riff(&anim_chunks)).unwrap();
        assert!(!cleaned.windows(4).any(|w| w == b"EXIF"));
        assert!(!cleaned.windows(4).any(|w| w == b"GPS!"));
        assert!(cleaned.windows(4).any(|w| w == b"VP8L"));
        // Sanitization is idempotent.
        assert_eq!(sanitize_logo(&cleaned).unwrap(), cleaned);

        // VP8 lossy chunk without RFC 6386 keyframe sync bytes (0x9D 0x01 0x2A) is rejected.
        let mut bad_vp8 = Vec::new();
        bad_vp8.extend_from_slice(b"VP8 ");
        bad_vp8.extend_from_slice(&10u32.to_le_bytes());
        bad_vp8.extend_from_slice(&[0u8; 10]);
        assert!(sanitize_logo(&wrap_riff(&bad_vp8)).is_err());

        // Valid VP8 lossy keyframe header passes.
        let mut ok_vp8 = Vec::new();
        ok_vp8.extend_from_slice(b"VP8 ");
        ok_vp8.extend_from_slice(&10u32.to_le_bytes());
        ok_vp8.extend_from_slice(&[0x00, 0x00, 0x00, 0x9D, 0x01, 0x2A, 0x01, 0x00, 0x01, 0x00]);
        assert!(sanitize_logo(&wrap_riff(&ok_vp8)).is_ok());
    }
}
