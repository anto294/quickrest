//! Fuzz target: an ID token from a provider (or from whoever pretends to be one), checked
//! against keys of the provider's JWKS. The input is the keys' JSON, a newline, the token.
//! Nothing may panic, and a token is never accepted: no input can sign with these keys.
#![no_main]

use libfuzzer_sys::fuzz_target;
use serde_json::Value;

// ---------------------------
//   fuzz_target
// ---------------------------
fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else {
        return;
    };
    let (keys, token) = text.split_once('\n').unwrap_or(("[]", text));
    let keys = match serde_json::from_str::<Value>(keys) {
        Ok(Value::Array(keys)) => keys,
        _ => Vec::new(),
    };
    let checked = quickrest::oidc::verify_id_token(token, &keys, "https://idp.test", "quickrest", "nonce", 1_800_000_000);
    // A signature needs the private key, which no input holds: only "none" or a key
    // confusion could let a token through, and both must be refused.
    assert!(checked.is_err(), "a forged ID token was accepted");
});
