//! Pure RFC 6238 TOTP (HMAC-SHA1, 30s period, 6 digits) and RFC 4648 Base32 helpers.
//!
//! Kept in `blinko-core` with zero external crypto dependencies so both PostgreSQL
//! and SQLite adapters share identical verification semantics.

use crate::{AppError, AppResult};

pub const TOTP_PERIOD_SECONDS: u64 = 30;
pub const TOTP_DIGITS: u32 = 6;
pub const TOTP_WINDOW_STEPS: i64 = 1;
const MIN_SECRET_BYTES: usize = 10;
const MAX_SECRET_BYTES: usize = 64;

const BASE32_ALPHABET: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

/// Encodes raw secret bytes into unpadded RFC 4648 Base32 uppercase text.
#[must_use]
pub fn encode_base32(bytes: &[u8]) -> String {
    let mut out = String::with_capacity((bytes.len() * 8).div_ceil(5));
    let mut buffer: u32 = 0;
    let mut bits: u8 = 0;
    for &byte in bytes {
        buffer = (buffer << 8) | u32::from(byte);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            let idx = ((buffer >> bits) & 0x1f) as usize;
            out.push(char::from(BASE32_ALPHABET[idx]));
        }
    }
    if bits > 0 {
        let idx = ((buffer << (5 - bits)) & 0x1f) as usize;
        out.push(char::from(BASE32_ALPHABET[idx]));
    }
    out
}

/// Decodes a Base32 TOTP secret (case-insensitive; ignores spaces, hyphens, and `=` padding).
pub fn decode_base32_secret(input: &str) -> AppResult<Vec<u8>> {
    let mut out = Vec::with_capacity(input.len() * 5 / 8);
    let mut buffer: u32 = 0;
    let mut bits: u8 = 0;
    let mut saw_padding = false;

    for ch in input.chars() {
        if ch.is_ascii_whitespace() || ch == '-' {
            continue;
        }
        if ch == '=' {
            saw_padding = true;
            continue;
        }
        if saw_padding {
            return Err(AppError::InvalidInput("invalid Base32 TOTP secret".into()));
        }
        let val: u8 = match ch.to_ascii_uppercase() {
            'A'..='Z' => (ch.to_ascii_uppercase() as u8) - b'A',
            '2'..='7' => (ch as u8) - b'2' + 26,
            _ => return Err(AppError::InvalidInput("invalid Base32 TOTP secret".into())),
        };
        buffer = (buffer << 5) | u32::from(val);
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push(((buffer >> bits) & 0xff) as u8);
        }
    }
    if out.len() < MIN_SECRET_BYTES || out.len() > MAX_SECRET_BYTES {
        return Err(AppError::InvalidInput(
            "TOTP secret must decode to 10..64 bytes".into(),
        ));
    }
    Ok(out)
}

/// Normalizes a Base32 secret to canonical uppercase without whitespace/hyphens/padding.
pub fn normalize_base32_secret(input: &str) -> AppResult<String> {
    let decoded = decode_base32_secret(input)?;
    Ok(encode_base32(&decoded))
}

/// Builds a standard `otpauth://totp/...` URI suitable for authenticator QR codes.
#[must_use]
pub fn build_otpauth_url(issuer: &str, account_name: &str, secret_base32: &str) -> String {
    let encoded_issuer = percent_encode(issuer);
    let encoded_account = percent_encode(account_name);
    format!(
        "otpauth://totp/{encoded_issuer}:{encoded_account}?secret={secret_base32}&issuer={encoded_issuer}&algorithm=SHA1&digits={TOTP_DIGITS}&period={TOTP_PERIOD_SECONDS}"
    )
}

/// Generates a 6-digit TOTP code for the given Unix timestamp (seconds).
#[must_use]
pub fn totp_at(secret_bytes: &[u8], unix_seconds: u64) -> String {
    let counter = unix_seconds / TOTP_PERIOD_SECONDS;
    hotp(secret_bytes, counter, TOTP_DIGITS)
}

/// Verifies a 6-digit TOTP code against a Base32 secret at `unix_seconds`
/// allowing `[-1, 0, +1]` 30-second steps for clock skew, returning the matched step.
pub fn verify_totp_step(
    secret_base32: &str,
    code: &str,
    unix_seconds: u64,
) -> AppResult<Option<u64>> {
    let trimmed = code.trim();
    if trimmed.len() != TOTP_DIGITS as usize || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return Ok(None);
    }
    let secret = decode_base32_secret(secret_base32)?;
    let base_step = i64::try_from(unix_seconds / TOTP_PERIOD_SECONDS).unwrap_or(0);
    let mut matched_step = None;
    for offset in -TOTP_WINDOW_STEPS..=TOTP_WINDOW_STEPS {
        if let Ok(step) = u64::try_from(base_step + offset) {
            let expected = hotp(&secret, step, TOTP_DIGITS);
            if constant_time_eq(trimmed.as_bytes(), expected.as_bytes()) {
                matched_step = Some(step);
            }
        }
    }
    Ok(matched_step)
}

/// Verifies a 6-digit TOTP code against a Base32 secret at `unix_seconds`
/// allowing `[-1, 0, +1]` 30-second steps for clock skew.
pub fn verify_totp(secret_base32: &str, code: &str, unix_seconds: u64) -> AppResult<bool> {
    Ok(verify_totp_step(secret_base32, code, unix_seconds)?.is_some())
}

fn hotp(secret: &[u8], counter: u64, digits: u32) -> String {
    let digest = hmac_sha1(secret, &counter.to_be_bytes());
    let offset = usize::from(digest[19] & 0x0f);
    let binary = (u32::from(digest[offset] & 0x7f) << 24)
        | (u32::from(digest[offset + 1]) << 16)
        | (u32::from(digest[offset + 2]) << 8)
        | u32::from(digest[offset + 3]);
    let modulo = 10_u32.pow(digits);
    let code = binary % modulo;
    let width = digits as usize;
    format!("{code:0width$}")
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn hmac_sha1(key: &[u8], message: &[u8]) -> [u8; 20] {
    const BLOCK_SIZE: usize = 64;
    let mut key_block = [0u8; BLOCK_SIZE];
    if key.len() > BLOCK_SIZE {
        let hashed = sha1(key);
        key_block[..20].copy_from_slice(&hashed);
    } else {
        key_block[..key.len()].copy_from_slice(key);
    }

    let mut ipad = [0x36u8; BLOCK_SIZE];
    let mut opad = [0x5cu8; BLOCK_SIZE];
    for i in 0..BLOCK_SIZE {
        ipad[i] ^= key_block[i];
        opad[i] ^= key_block[i];
    }

    let mut inner = Vec::with_capacity(BLOCK_SIZE + message.len());
    inner.extend_from_slice(&ipad);
    inner.extend_from_slice(message);
    let inner_hash = sha1(&inner);

    let mut outer = Vec::with_capacity(BLOCK_SIZE + 20);
    outer.extend_from_slice(&opad);
    outer.extend_from_slice(&inner_hash);
    sha1(&outer)
}

fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h0: u32 = 0x6745_2301;
    let mut h1: u32 = 0xEFCD_AB89;
    let mut h2: u32 = 0x98BA_DCFE;
    let mut h3: u32 = 0x1032_5476;
    let mut h4: u32 = 0xC3D2_E1F0;

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity(data.len() + 72);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while padded.len() % 64 != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    let mut w = [0u32; 80];
    for chunk in padded.as_chunks::<64>().0 {
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }

        let (mut a, mut b, mut c, mut d, mut e) = (h0, h1, h2, h3, h4);
        for (i, &word) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A82_7999),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC),
                _ => (b ^ c ^ d, 0xCA62_C1D6),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(word);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }

        h0 = h0.wrapping_add(a);
        h1 = h1.wrapping_add(b);
        h2 = h2.wrapping_add(c);
        h3 = h3.wrapping_add(d);
        h4 = h4.wrapping_add(e);
    }

    let mut out = [0u8; 20];
    out[0..4].copy_from_slice(&h0.to_be_bytes());
    out[4..8].copy_from_slice(&h1.to_be_bytes());
    out[8..12].copy_from_slice(&h2.to_be_bytes());
    out[12..16].copy_from_slice(&h3.to_be_bytes());
    out[16..20].copy_from_slice(&h4.to_be_bytes());
    out
}

fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_rfc6238_sha1_test_vectors() {
        let secret = b"12345678901234567890";
        let secret_b32 = encode_base32(secret);
        assert_eq!(secret_b32, "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ");
        assert_eq!(decode_base32_secret(&secret_b32).unwrap(), secret);

        for (ts, expected_8, expected_6) in [
            (59_u64, "94287082", "287082"),
            (1_111_111_109, "07081804", "081804"),
            (1_111_111_111, "14050471", "050471"),
            (1_234_567_890, "89005924", "005924"),
            (2_000_000_000, "69279037", "279037"),
            (20_000_000_000, "65353130", "353130"),
        ] {
            assert_eq!(hotp(secret, ts / 30, 8), expected_8);
            assert_eq!(totp_at(secret, ts), expected_6);
            assert!(verify_totp(&secret_b32, expected_6, ts).unwrap());
        }
    }

    #[test]
    fn accepts_adjacent_steps_and_rejects_outside_window_or_malformed_codes() {
        let secret = b"12345678901234567890";
        let secret_b32 = encode_base32(secret);
        let code_at_90 = totp_at(secret, 90);
        assert_eq!(
            verify_totp_step(&secret_b32, &code_at_90, 60).unwrap(),
            Some(3)
        );
        assert_eq!(
            verify_totp_step(&secret_b32, &code_at_90, 90).unwrap(),
            Some(3)
        );
        assert_eq!(
            verify_totp_step(&secret_b32, &code_at_90, 120).unwrap(),
            Some(3)
        );
        assert_eq!(
            verify_totp_step(&secret_b32, &code_at_90, 150).unwrap(),
            None
        );
        assert!(verify_totp(&secret_b32, &code_at_90, 60).unwrap());
        assert!(verify_totp(&secret_b32, &code_at_90, 90).unwrap());
        assert!(verify_totp(&secret_b32, &code_at_90, 120).unwrap());
        assert!(!verify_totp(&secret_b32, &code_at_90, 150).unwrap());
        assert!(!verify_totp(&secret_b32, "12345", 90).unwrap());
        assert!(!verify_totp(&secret_b32, "abcdef", 90).unwrap());
        assert!(decode_base32_secret("short").is_err());
        assert!(decode_base32_secret("INVALID!SECRET!BASE32").is_err());
    }

    #[test]
    fn builds_encoded_otpauth_url() {
        let url = build_otpauth_url("Blinko", "alice@example.com", "JBSWY3DPEHPK3PXP");
        assert_eq!(
            url,
            "otpauth://totp/Blinko:alice%40example.com?secret=JBSWY3DPEHPK3PXP&issuer=Blinko&algorithm=SHA1&digits=6&period=30"
        );
    }
}
