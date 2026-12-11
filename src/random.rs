//! Random values for secrets, from the operating system's generator.

/// The letters of a URL-safe token.
const URL_SAFE: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

// ---------------------------
//   bytes
// ---------------------------
/// count random bytes. Panics only when the system has no random source, which nothing here can work without.
pub fn bytes(count: usize) -> Vec<u8> {
    let mut buffer = vec![0u8; count];
    getrandom::fill(&mut buffer).expect("the system's random generator");
    buffer
}

// ---------------------------
//   choice
// ---------------------------
/// count characters picked uniformly from alphabet (at most 256 letters), by rejection sampling.
pub fn choice(alphabet: &[u8], count: usize) -> String {
    assert!(
        !alphabet.is_empty() && alphabet.len() <= 256,
        "an alphabet of 1 to 256 letters"
    );
    let len = alphabet.len();
    // The largest multiple of len that fits in a byte: values past it would favour the first letters.
    let limit = 256 - 256 % len;
    let mut out = String::with_capacity(count);
    while out.len() < count {
        for byte in bytes(count * 2) {
            if usize::from(byte) < limit && out.len() < count {
                out.push(char::from(alphabet[usize::from(byte) % len]));
            }
        }
    }
    out
}

// ---------------------------
//   token
// ---------------------------
/// A URL-safe token of count characters (6 bits each).
pub fn token(count: usize) -> String {
    choice(URL_SAFE, count)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn choice_uses_only_the_alphabet() {
        let text = choice(b"ab", 200);
        assert_eq!(text.len(), 200);
        assert!(text.chars().all(|c| c == 'a' || c == 'b'));
        assert!(text.contains('a') && text.contains('b'));
    }

    #[test]
    fn tokens_differ() {
        assert_ne!(token(32), token(32));
        assert_eq!(bytes(16).len(), 16);
    }
}
