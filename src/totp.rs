//! Time-based one-time passwords (RFC 6238) for the second factor of the login.
//!
//! The usual authenticator apps take the secret as base32, SHA-1, 6 digits and 30 second
//! steps: nothing else is offered. A code is accepted for the step before and after the
//! current one (clocks drift), and only once: the counter of the last code accepted is kept,
//! so a code seen over a shoulder or in a log cannot be used again.
//!
//! Recovery codes stand in for a lost phone: RECOVERY_CODES random codes of 10 base32
//! letters (50 bits), each usable once, kept as SHA-256 hashes (they are random, not
//! passwords: no slow hash is needed).

use std::time::{SystemTime, UNIX_EPOCH};

use hmac::{Hmac, KeyInit, Mac};
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use sha1::Sha1;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use crate::random;

/// Digits of a code.
pub const DIGITS: usize = 6;
/// Seconds of a step.
pub const STEP: i64 = 30;
/// Steps of drift accepted on either side of the current one.
const DRIFT: i64 = 1;
/// Random bytes of a secret.
const SECRET_BYTES: usize = 20;
/// Recovery codes made at once.
pub const RECOVERY_CODES: usize = 8;
/// Letters of a recovery code.
const RECOVERY_LENGTH: usize = 10;
/// The base32 alphabet.
const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

// ---------------------------
//   new_secret
// ---------------------------
/// A new random secret, base32 without padding (what the apps expect).
pub fn new_secret() -> String {
    data_encoding::BASE32_NOPAD.encode(&random::bytes(SECRET_BYTES))
}

// ---------------------------
//   key_of
// ---------------------------
/// The bytes of a base32 secret (case, spaces and missing padding do not matter); None when it is not base32.
fn key_of(secret: &str) -> Option<Vec<u8>> {
    let clean: String = secret.chars().filter(|c| *c != ' ').collect::<String>().to_ascii_uppercase();
    let clean = clean.trim_end_matches('=');
    data_encoding::BASE32_NOPAD.decode(clean.as_bytes()).ok()
}

// ---------------------------
//   code_at
// ---------------------------
/// The code of a step counter (RFC 4226 HOTP); None for a secret that is not base32.
pub fn code_at(secret: &str, counter: i64) -> Option<String> {
    let key = key_of(secret)?;
    let mut mac = <Hmac<Sha1> as KeyInit>::new_from_slice(&key).ok()?;
    mac.update(&counter.to_be_bytes());
    let digest = mac.finalize().into_bytes();
    let offset = usize::from(digest[digest.len() - 1] & 0x0F);
    let value = u32::from_be_bytes([digest[offset], digest[offset + 1], digest[offset + 2], digest[offset + 3]]) & 0x7FFF_FFFF;
    Some(format!("{:0width$}", value % 1_000_000, width = DIGITS))
}

// ---------------------------
//   now
// ---------------------------
/// The current Unix time in seconds.
pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

// ---------------------------
//   verify
// ---------------------------
/// The step counter that code matches, newer than last; None when it matches none.
///
/// Every candidate is compared (in constant time), so the time taken does not tell which
/// step matched.
pub fn verify(secret: &str, code: &str, last: i64, now: i64) -> Option<i64> {
    let digits: String = code.chars().filter(|c| !c.is_whitespace()).collect();
    if digits.len() != DIGITS || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let current = now.div_euclid(STEP);
    let mut found = None;
    for counter in current - DRIFT..=current + DRIFT {
        let expected = code_at(secret, counter)?;
        let same: bool = expected.as_bytes().ct_eq(digits.as_bytes()).into();
        if same && counter > last && found.is_none() {
            found = Some(counter);
        }
    }
    found
}

// ---------------------------
//   uri
// ---------------------------
/// The otpauth:// address an authenticator app takes (as a QR code or pasted).
pub fn uri(secret: &str, account: &str, issuer: &str) -> String {
    let label = utf8_percent_encode(&format!("{issuer}:{account}"), NON_ALPHANUMERIC).to_string();
    let issuer = utf8_percent_encode(issuer, NON_ALPHANUMERIC);
    format!("otpauth://totp/{label}?secret={secret}&issuer={issuer}&algorithm=SHA1&digits={DIGITS}&period={STEP}")
}

// ---------------------------
//   new_recovery_codes
// ---------------------------
/// RECOVERY_CODES new recovery codes, written as two groups of five letters.
pub fn new_recovery_codes() -> Vec<String> {
    (0..RECOVERY_CODES)
        .map(|_| {
            let raw = random::choice(ALPHABET, RECOVERY_LENGTH);
            format!("{}-{}", &raw[..5], &raw[5..])
        })
        .collect()
}

// ---------------------------
//   recovery_hash
// ---------------------------
/// The hash a recovery code is kept as; dashes, spaces and case do not matter.
pub fn recovery_hash(code: &str) -> String {
    let clean: String = code
        .to_uppercase()
        .chars()
        .filter(|c| c.is_ascii() && ALPHABET.contains(&(*c as u8)))
        .collect();
    hex::encode(Sha256::digest(clean.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc_6238_vector() {
        // RFC 6238, SHA-1, T = 59 s: 94287082 (8 digits), so 287082 with 6.
        let secret = data_encoding::BASE32_NOPAD.encode(b"12345678901234567890");
        assert_eq!(code_at(&secret, 1).unwrap(), "287082");
        assert_eq!(verify(&secret, "287 082", 0, 59), Some(1));
        assert_eq!(verify(&secret, "287082", 1, 59), None, "a code is used once");
        assert_eq!(verify(&secret, "28708", 0, 59), None);
        assert_eq!(verify(&secret, "28708x", 0, 59), None);
        assert_eq!(verify("not base32!", "287082", 0, 59), None);
    }

    #[test]
    fn secrets_and_recovery() {
        let secret = new_secret();
        assert_eq!(secret.len(), 32);
        let code = code_at(&secret.to_lowercase(), now() / STEP).unwrap();
        assert!(verify(&secret, &code, 0, now()).is_some());
        let codes = new_recovery_codes();
        assert_eq!(codes.len(), RECOVERY_CODES);
        assert_eq!(
            recovery_hash(&codes[0]),
            recovery_hash(&codes[0].to_lowercase().replace('-', " "))
        );
        assert!(uri(&secret, "admin user", "quickrest").starts_with("otpauth://totp/quickrest%3Aadmin%20user?secret="));
    }
}
