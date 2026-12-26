//! ChaCha20-Poly1305 (RFC 8439) through `ring`, which the TLS stack already
//! ships, so EBP needs no separate cipher crate. The byte layout is the
//! standard one (12-byte nonce, 16-byte tag appended to the ciphertext), so
//! data written by the earlier RustCrypto-based version opens unchanged; the
//! RFC 8439 test vector below pins that.

use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, CHACHA20_POLY1305};
use zeroize::Zeroize;

pub const NONCE_LEN: usize = 12;
pub const TAG_LEN: usize = 16;

fn key(key: &[u8; 32]) -> LessSafeKey {
    // A 32-byte key is always valid for ChaCha20-Poly1305.
    LessSafeKey::new(UnboundKey::new(&CHACHA20_POLY1305, key).expect("32-byte key"))
}

/// Returns ciphertext || tag.
pub fn seal(k: &[u8; 32], nonce: &[u8; NONCE_LEN], aad: &[u8], plaintext: &[u8]) -> Vec<u8> {
    let mut buf = Vec::with_capacity(plaintext.len() + TAG_LEN);
    buf.extend_from_slice(plaintext);
    seal_in_place_append_tag(k, nonce, aad, &mut buf);
    buf
}

/// Encrypts `in_out` in place with `ring`'s ChaCha20-Poly1305 and appends the
/// 16-byte authentication tag without copying the payload.
pub fn seal_in_place_append_tag(
    k: &[u8; 32],
    nonce: &[u8; NONCE_LEN],
    aad: &[u8],
    in_out: &mut Vec<u8>,
) {
    key(k)
        .seal_in_place_append_tag(Nonce::assume_unique_for_key(*nonce), Aad::from(aad), in_out)
        .expect("sealing in memory cannot fail");
}

/// Encrypts `in_out[prefix_len..]` in place using `in_out[..prefix_len]` as
/// associated data, then appends the 16-byte Poly1305 tag to `in_out`.
/// Callers that reserve `prefix_len + plaintext_len + TAG_LEN` up front pay
/// zero extra payload copies or reallocations.
///
/// # Panics
///
/// Panics if `prefix_len > in_out.len()`.
pub fn seal_in_place_after_prefix(
    k: &[u8; 32],
    nonce: &[u8; NONCE_LEN],
    prefix_len: usize,
    in_out: &mut Vec<u8>,
) {
    assert!(
        prefix_len <= in_out.len(),
        "prefix_len ({prefix_len}) exceeds buffer length ({})",
        in_out.len()
    );
    let (aad, payload) = in_out.split_at_mut(prefix_len);
    let tag = key(k)
        .seal_in_place_separate_tag(
            Nonce::assume_unique_for_key(*nonce),
            Aad::from(&*aad),
            payload,
        )
        .expect("sealing in memory cannot fail");
    in_out.extend_from_slice(tag.as_ref());
}

/// Decrypts `in_out` (ciphertext || tag) in place and returns the authenticated
/// plaintext slice, or `None` for a wrong key, wrong AAD, or any tampering
/// (indistinguishable). On authentication failure, `in_out` is zeroized so
/// unauthenticated decrypted bytes cannot linger in memory.
pub fn open_in_place<'a>(
    k: &[u8; 32],
    nonce: &[u8; NONCE_LEN],
    aad: &[u8],
    in_out: &'a mut [u8],
) -> Option<&'a mut [u8]> {
    let opened_len = key(k)
        .open_in_place(Nonce::assume_unique_for_key(*nonce), Aad::from(aad), in_out)
        .map(|plain| plain.len());
    match opened_len {
        Ok(n) => Some(&mut in_out[..n]),
        Err(_) => {
            in_out.zeroize();
            None
        }
    }
}

/// `None` for a wrong key, wrong AAD, or any tampering (indistinguishable).
pub fn open(
    k: &[u8; 32],
    nonce: &[u8; NONCE_LEN],
    aad: &[u8],
    ciphertext_and_tag: &[u8],
) -> Option<Vec<u8>> {
    let mut buf = ciphertext_and_tag.to_vec();
    let n = open_in_place(k, nonce, aad, &mut buf)?.len();
    buf.truncate(n);
    Some(buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    // RFC 8439 section 2.8.2.
    #[test]
    fn matches_the_rfc_8439_test_vector() {
        let k: [u8; 32] = core::array::from_fn(|i| 0x80 + i as u8);
        let nonce: [u8; 12] = hex::decode("070000004041424344454647")
            .unwrap()
            .try_into()
            .unwrap();
        let aad = hex::decode("50515253c0c1c2c3c4c5c6c7").unwrap();
        let pt = b"Ladies and Gentlemen of the class of '99: If I could offer you only one tip for the future, sunscreen would be it.";
        let out = seal(&k, &nonce, &aad, pt);
        let expect_tag = "1ae10b594f09e26a7e902ecbd0600691";
        assert_eq!(hex::encode(&out[out.len() - TAG_LEN..]), expect_tag);
        assert_eq!(hex::encode(&out[..16]), "d31a8d34648e60db7b86afbc53ef7ec2");
        assert_eq!(open(&k, &nonce, &aad, &out).unwrap(), pt);
    }

    #[test]
    fn wrong_aad_or_tampering_fails() {
        let k = [7u8; 32];
        let n = [1u8; 12];
        let mut ct = seal(&k, &n, b"row-1", b"secret");
        assert!(open(&k, &n, b"row-2", &ct).is_none());
        ct[0] ^= 1;
        assert!(open(&k, &n, b"row-1", &ct).is_none());
    }

    #[test]
    fn open_in_place_wipes_buffer_on_tag_mismatch() {
        let k = [7u8; 32];
        let n = [1u8; 12];
        let pt = b"sensitive backup plaintext that must never linger";
        let mut buf = seal(&k, &n, b"aad", pt);
        // Flip a bit in the authentication tag so ChaCha20 decrypts in place
        // before Poly1305 rejects the tag.
        let last = buf.len() - 1;
        buf[last] ^= 0x01;
        assert!(open_in_place(&k, &n, b"aad", &mut buf).is_none());
        assert!(
            buf.iter().all(|&b| b == 0),
            "open_in_place must zeroize the entire buffer on tag mismatch"
        );
    }

    #[test]
    fn in_place_helpers_match_allocating_seal_and_open_bit_for_bit() {
        let k: [u8; 32] = core::array::from_fn(|i| 0x80 + i as u8);
        let nonce: [u8; 12] = hex::decode("070000004041424344454647")
            .unwrap()
            .try_into()
            .unwrap();
        let aad = hex::decode("50515253c0c1c2c3c4c5c6c7").unwrap();
        let pt = b"Ladies and Gentlemen of the class of '99: If I could offer you only one tip for the future, sunscreen would be it.";

        let expected_ct = seal(&k, &nonce, &aad, pt);

        // seal_in_place_append_tag produces identical ciphertext + tag without reallocating.
        let mut buf = Vec::with_capacity(pt.len() + TAG_LEN);
        buf.extend_from_slice(pt);
        let cap_before = buf.capacity();
        seal_in_place_append_tag(&k, &nonce, &aad, &mut buf);
        assert_eq!(buf.capacity(), cap_before, "should not reallocate");
        assert_eq!(buf, expected_ct);

        // seal_in_place_after_prefix produces aad || ciphertext || tag without reallocating.
        let mut prefixed = Vec::with_capacity(aad.len() + pt.len() + TAG_LEN);
        prefixed.extend_from_slice(&aad);
        prefixed.extend_from_slice(pt);
        let prefixed_cap = prefixed.capacity();
        seal_in_place_after_prefix(&k, &nonce, aad.len(), &mut prefixed);
        assert_eq!(prefixed.capacity(), prefixed_cap, "should not reallocate");
        assert_eq!(&prefixed[..aad.len()], aad.as_slice());
        assert_eq!(&prefixed[aad.len()..], expected_ct.as_slice());

        // open_in_place decrypts cleanly in place and rejects tampered AAD/ciphertext.
        let mut wrong_aad = expected_ct.clone();
        assert!(open_in_place(&k, &nonce, b"wrong-aad", &mut wrong_aad).is_none());
        let mut tampered = expected_ct.clone();
        tampered[0] ^= 1;
        assert!(open_in_place(&k, &nonce, &aad, &mut tampered).is_none());

        let mut work = expected_ct;
        let plain = open_in_place(&k, &nonce, &aad, &mut work).unwrap();
        assert_eq!(plain, pt);
    }
}
