//! The shop's own look on the checkout page: an optional logo and an accent colour.
//!
//! The owner sets them on the Settings tab. The logo is stored in `settings` (hex), at most
//! 500 KB, and must really be a PNG, JPEG or WebP picture: the server reads the file's first bytes
//! and ignores what the browser says it is. SVG is refused (it can carry scripts). The picture is
//! served from this server (`/brand/logo`), so the checkout page loads nothing from anywhere else.
//! Nothing here touches money.

use rusqlite::Connection;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::error::AppError;
use crate::settings;

const LOGO_KEY: &str = "brand_logo_hex";
const ACCENT_KEY: &str = "brand_accent";
/// The largest logo accepted, in bytes.
pub const MAX_LOGO_BYTES: usize = 500 * 1024;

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

/// Strip metadata (EXIF/GPS, XMP, comments, text chunks) and trailing polyglot
/// bytes from PNG, JPEG, and WebP logos in pure Rust before storing them.
/// Refuses malformed/truncated uploads rather than storing unstripped raw bytes.
pub fn sanitize_logo(bytes: &[u8]) -> Result<Vec<u8>, AppError> {
    let kind = check_logo(bytes)?;
    let cleaned = match kind {
        "image/png" => strip_png_metadata(bytes),
        "image/jpeg" => strip_jpeg_metadata(bytes),
        "image/webp" => strip_webp_metadata(bytes),
        _ => None,
    };
    cleaned.ok_or_else(|| {
        AppError::BadRequest(
            "That picture looks damaged — please export it again as PNG, JPEG or WebP.".into(),
        )
    })
}

/// Keep only safe rendering PNG chunks (`IHDR`, `PLTE`, `tRNS`, `gAMA`, `cHRM`,
/// `sRGB`, `iCCP`, `IDAT`, `IEND`), dropping metadata (`eXIf`, `tEXt`, `zTXt`,
/// `iTXt`, `tIME`, etc.) and any trailing bytes after `IEND`.
fn strip_png_metadata(bytes: &[u8]) -> Option<Vec<u8>> {
    const SIG: &[u8; 8] = &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    if !bytes.starts_with(SIG) || bytes.len() < 8 + 12 {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len());
    out.extend_from_slice(SIG);
    let mut pos = 8usize;
    let mut saw_ihdr = false;
    let mut saw_iend = false;

    while pos < bytes.len() {
        let len_bytes: [u8; 4] = bytes.get(pos..pos.checked_add(4)?)?.try_into().ok()?;
        let data_len = u32::from_be_bytes(len_bytes) as usize;
        let kind: [u8; 4] = bytes
            .get(pos.checked_add(4)?..pos.checked_add(8)?)?
            .try_into()
            .ok()?;
        let chunk_end = pos.checked_add(12)?.checked_add(data_len)?;
        let chunk = bytes.get(pos..chunk_end)?;

        if &kind == b"IHDR" {
            saw_ihdr = true;
        }
        let keep = matches!(
            &kind,
            b"IHDR" | b"PLTE" | b"tRNS" | b"gAMA" | b"cHRM" | b"sRGB" | b"iCCP" | b"IDAT" | b"IEND"
        );
        if keep {
            out.extend_from_slice(chunk);
        }
        pos = chunk_end;
        if &kind == b"IEND" {
            saw_iend = true;
            break;
        }
    }

    (saw_ihdr && saw_iend).then_some(out)
}

/// Strip JPEG `APP1`–`APP15` (EXIF/GPS/XMP/IPTC), `COM` comments, and any
/// trailing bytes past `EOI` (`FF D9`), preserving `SOI`, `APP0` (JFIF),
/// quantization/Huffman tables, frame headers, and entropy-coded scan data.
fn strip_jpeg_metadata(bytes: &[u8]) -> Option<Vec<u8>> {
    if bytes.len() < 4 || bytes[0] != 0xFF || bytes[1] != 0xD8 {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len());
    out.extend_from_slice(&[0xFF, 0xD8]);
    let mut pos = 2usize;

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
            out.extend_from_slice(&[0xFF, 0xD9]);
            return Some(out);
        }
        // Standalone markers with no length prefix (RST0..RST7, TEM, SOI).
        if matches!(marker, 0xD0..=0xD8 | 0x01) {
            out.extend_from_slice(&[0xFF, marker]);
            continue;
        }
        let seg_len_bytes: [u8; 2] = bytes.get(pos..pos.checked_add(2)?)?.try_into().ok()?;
        let seg_len = u16::from_be_bytes(seg_len_bytes) as usize;
        if seg_len < 2 {
            return None;
        }
        let seg_end = pos.checked_add(seg_len)?;
        let seg_body = bytes.get(pos..seg_end)?;

        // Drop APP1..APP15 (0xE1..=0xEF) and COM (0xFE).
        let drop_seg = matches!(marker, 0xE1..=0xEF | 0xFE);
        if !drop_seg {
            out.extend_from_slice(&[0xFF, marker]);
            out.extend_from_slice(seg_body);
        }
        pos = seg_end;

        // SOS (0xDA): entropy-coded scan follows until the next unescaped marker.
        if marker == 0xDA {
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
                    // Found next marker (typically EOI 0xD9 or another scan/table).
                    break;
                }
                pos += 1;
            }
            out.extend_from_slice(bytes.get(scan_start..pos)?);
        }
    }
    None
}

/// Strip WebP `EXIF` and `XMP ` chunks, clear EXIF/XMP bits in `VP8X` if present,
/// rewrite the RIFF length header, and discard trailing bytes past the RIFF container.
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
    let mut saw_image = false;

    while pos < container_end {
        let fourcc: [u8; 4] = bytes.get(pos..pos.checked_add(4)?)?.try_into().ok()?;
        let chunk_len = u32::from_le_bytes(bytes.get(pos + 4..pos + 8)?.try_into().ok()?) as usize;
        let padded_len = chunk_len.checked_add(chunk_len & 1)?;
        let chunk_end = pos.checked_add(8)?.checked_add(padded_len)?;
        if chunk_end > container_end {
            return None;
        }
        if matches!(&fourcc, b"VP8 " | b"VP8L" | b"ANMF") {
            saw_image = true;
        }
        if &fourcc == b"EXIF" || &fourcc == b"XMP " {
            pos = chunk_end;
            continue;
        }
        if &fourcc == b"VP8X" && chunk_len >= 1 {
            let mut chunk = bytes.get(pos..chunk_end)?.to_vec();
            // Clear EXIF (bit 3 = 0x08) and XMP (bit 2 = 0x04) feature flags.
            chunk[8] &= !(0x08 | 0x04);
            payload.extend_from_slice(&chunk);
        } else {
            payload.extend_from_slice(bytes.get(pos..chunk_end)?);
        }
        pos = chunk_end;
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

pub fn set_logo(conn: &Connection, bytes: &[u8]) -> Result<(), AppError> {
    let cleaned = sanitize_logo(bytes)?;
    settings::set(conn, LOGO_KEY, &hex::encode(&cleaned))
}

pub fn clear_logo(conn: &Connection) -> Result<(), AppError> {
    settings::set(conn, LOGO_KEY, "")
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

/// Relative luminance (0.0 = black, 1.0 = white) of a valid `#rrggbb` colour.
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

/// Readable button text colour for a `#rrggbb` accent colour.
pub fn on_accent(accent: &str) -> &'static str {
    match luminance(accent) {
        Some(l) if l < 0.55 => "#ffffff",
        _ => "#1d1530",
    }
}

/// True when a colour is so light it can look faint against white cards.
pub fn is_very_light(accent: &str) -> bool {
    luminance(accent).is_some_and(|l| l > 0.88)
}

/// What the checkout page is told.
pub fn view(conn: &Connection) -> Result<Value, AppError> {
    let logo = logo(conn)?.map(|(_, b)| format!("/brand/logo?v={}", logo_version(&b)));
    Ok(json!({ "accent": accent(conn)?, "logo": logo }))
}

/// What the Settings tab is told (adds contrast info and the shop's name for the live preview).
pub fn admin_view(conn: &Connection) -> Result<Value, AppError> {
    let acc = accent(conn)?;
    let logo = logo(conn)?.map(|(_, b)| format!("/brand/logo?v={}", logo_version(&b)));
    let eff = acc.as_deref().unwrap_or("#ff8a00");
    let store_name: Option<String> = conn
        .query_row(
            "SELECT name FROM stores ORDER BY created_at LIMIT 1",
            [],
            |r| r.get(0),
        )
        .ok();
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
        assert_eq!(view(&c).unwrap(), json!({"accent": null, "logo": null}));
        set_logo(&c, PNG).unwrap();
        set_accent(&c, Some("#1A7F5A")).unwrap();
        let v = view(&c).unwrap();
        assert_eq!(v["accent"], "#1a7f5a");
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
        assert_eq!(view(&c).unwrap(), json!({"accent": null, "logo": null}));
    }

    #[test]
    fn contrast_and_admin_view_help_the_live_preview() {
        assert_eq!(on_accent("#1a3f8f"), "#ffffff");
        assert_eq!(on_accent("#ff8a00"), "#1d1530");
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
        out.extend_from_slice(&[0u8; 4]); // placeholder CRC
        out
    }

    #[test]
    fn png_metadata_and_trailing_polyglot_are_stripped() {
        let mut raw = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        raw.extend(png_chunk(b"IHDR", &[0u8; 13]));
        raw.extend(png_chunk(b"tEXt", b"Author\0GPS-SECRET-LOCATION"));
        raw.extend(png_chunk(b"eXIf", b"Exif\0\0CAMERA-SERIAL-123"));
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
        assert!(!cleaned.windows(10).any(|w| w == b"GPS-SECRET"));
        assert!(!cleaned.windows(8).any(|w| w == b"<script>"));
    }

    #[test]
    fn jpeg_exif_comments_and_trailing_bytes_are_stripped() {
        let mut raw = vec![0xFF, 0xD8];
        // APP0 (JFIF) — kept
        raw.extend_from_slice(&[0xFF, 0xE0, 0x00, 0x07, b'J', b'F', b'I', b'F', 0]);
        // APP1 (EXIF/GPS) — stripped
        let exif = b"Exif\0\0GPS-LAT-LON";
        raw.extend_from_slice(&[0xFF, 0xE1]);
        raw.extend_from_slice(&((exif.len() + 2) as u16).to_be_bytes());
        raw.extend_from_slice(exif);
        // COM (comment) — stripped
        let com = b"SECRET-COMMENT";
        raw.extend_from_slice(&[0xFF, 0xFE]);
        raw.extend_from_slice(&((com.len() + 2) as u16).to_be_bytes());
        raw.extend_from_slice(com);
        // SOS + entropy scan (including 0xFF 0xFF fill-byte before RST0) + EOI — kept
        raw.extend_from_slice(&[0xFF, 0xDA, 0x00, 0x04, 0x01, 0x02]);
        raw.extend_from_slice(&[0xAA, 0xFF, 0x00, 0xBB, 0xFF, 0xFF, 0xD0, 0xCC]);
        raw.extend_from_slice(&[0xFF, 0xFF, 0xD9]);
        // Trailing polyglot bytes — stripped
        raw.extend_from_slice(b"<html>polyglot</html>");

        let cleaned = sanitize_logo(&raw).unwrap();
        assert!(cleaned.starts_with(&[0xFF, 0xD8, 0xFF, 0xE0]));
        assert!(cleaned.ends_with(&[0xFF, 0xD9]));
        assert!(cleaned.windows(4).any(|w| w == [0xFF, 0xFF, 0xD0, 0xCC]));
        assert!(!cleaned.windows(7).any(|w| w == b"GPS-LAT"));
        assert!(!cleaned.windows(14).any(|w| w == b"SECRET-COMMENT"));
        assert!(!cleaned.windows(8).any(|w| w == b"polyglot"));
    }

    #[test]
    fn webp_exif_xmp_and_trailing_bytes_are_stripped() {
        let mut chunks = Vec::new();
        // VP8X chunk (10 bytes payload, EXIF=0x08 | XMP=0x04 | ALPHA=0x10 = 0x1C)
        chunks.extend_from_slice(b"VP8X");
        chunks.extend_from_slice(&10u32.to_le_bytes());
        chunks.extend_from_slice(&[0x1C, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        // VP8L image chunk (4 bytes)
        chunks.extend_from_slice(b"VP8L");
        chunks.extend_from_slice(&4u32.to_le_bytes());
        chunks.extend_from_slice(&[0x2F, 1, 2, 3]);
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
        // VP8X flag byte had 0x08|0x04 cleared, leaving 0x10 (ALPHA).
        assert_eq!(&cleaned[12..16], b"VP8X");
        assert_eq!(cleaned[20], 0x10);
        assert!(!cleaned.windows(4).any(|w| w == b"EXIF"));
        assert!(!cleaned.windows(4).any(|w| w == b"XMP "));
        assert!(!cleaned.windows(8).any(|w| w == b"TRAILING"));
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

        let mut valid_jpg = vec![
            0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x07, b'J', b'F', b'I', b'F', 0,
        ];
        valid_jpg.extend_from_slice(&[
            0xFF, 0xE1, 0x00, 0x0A, b'E', b'x', b'i', b'f', 0, 0, b'G', b'P',
        ]);
        valid_jpg.extend_from_slice(&[
            0xFF, 0xDA, 0x00, 0x04, 0x01, 0x02, 0xAA, 0xFF, 0x00, 0xBB, 0xFF, 0xD9,
        ]);

        let mut valid_webp = Vec::new();
        valid_webp.extend_from_slice(b"RIFF");
        valid_webp.extend_from_slice(&28u32.to_le_bytes());
        valid_webp.extend_from_slice(b"WEBP");
        valid_webp.extend_from_slice(b"VP8L");
        valid_webp.extend_from_slice(&4u32.to_le_bytes());
        valid_webp.extend_from_slice(&[0x2F, 1, 2, 3]);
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
                    raw.extend(png_chunk(b"IHDR", &[0u8; 13]));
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
                    let mut raw = vec![
                        0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x07, b'J', b'F', b'I', b'F', 0,
                    ];
                    let marker = if rng.below(2) == 0 {
                        0xFEu8
                    } else {
                        0xE1u8 + rng.below(15) as u8
                    };
                    let seg = rng.bytes(40);
                    raw.extend_from_slice(&[0xFF, marker]);
                    raw.extend_from_slice(&((seg.len() + 2) as u16).to_be_bytes());
                    raw.extend_from_slice(&seg);
                    raw.extend_from_slice(&[0xFF, 0xDA, 0x00, 0x04, 0x01, 0x02]);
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
}
