//! Checks of texts that reach a file, a command line or a log: printable, one line.

// ---------------------------
//   printable
// ---------------------------
/// Whether every character can be shown: no control character, no line or paragraph
/// separator, no space but the plain one, and no invisible formatting character (zero
/// width, bidirectional overrides) that would make a name look like another.
pub fn printable(text: &str) -> bool {
    text.chars().all(|c| {
        let code = u32::from(c);
        !(c.is_control()
            || (c.is_whitespace() && c != ' ')
            || code == 0xAD
            || (0x200B..=0x200F).contains(&code)
            || (0x202A..=0x202E).contains(&code)
            || (0x2060..=0x206F).contains(&code)
            || code == 0xFEFF
            || (0xFFF9..=0xFFFB).contains(&code)
            || (0xE000..=0xF8FF).contains(&code))
    })
}

// ---------------------------
//   clip
// ---------------------------
/// At most limit characters of text, for a log line or an error parameter.
pub fn clip(text: &str, limit: usize) -> String {
    text.chars().take(limit).collect()
}

// ---------------------------
//   Names in headers
// ---------------------------
/// What header_name encodes besides the bytes outside ASCII: control characters and "%".
const NAME_ESCAPES: &percent_encoding::AsciiSet = &percent_encoding::CONTROLS.add(b'%');

/// A name for a header between the gateway and the core, percent-encoded: a header holds
/// visible ASCII only, and a name with an accent would not get through (it was audited
/// as "?"). Plain names stay as they are.
pub fn header_name(name: &str) -> String {
    percent_encoding::utf8_percent_encode(name, NAME_ESCAPES).to_string()
}

/// The name header_name encoded, without control characters (it goes to a log).
pub fn name_of_header(value: &str) -> String {
    percent_encoding::percent_decode_str(value)
        .decode_utf8_lossy()
        .chars()
        .filter(|c| !c.is_control())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn printable_texts() {
        assert!(printable("Backup di casa – ok ✓"));
        assert!(!printable("a\nb"));
        assert!(!printable("a\tb"));
        assert!(!printable("evil\u{202E}txt"));
        assert!(!printable("zero\u{200B}width"));
        assert_eq!(clip("àbcdef", 3), "àbc");
    }

    #[test]
    fn names_in_headers() {
        for name in ["token:ci", "sso:jürgen", "Sauvegarde été 100%", "ann\"x", "名前"] {
            let sent = header_name(name);
            assert!(sent.bytes().all(|b| (0x20..0x7f).contains(&b)), "{sent}");
            assert_eq!(name_of_header(&sent), name);
        }
        assert_eq!(header_name("token:ci"), "token:ci");
        assert_eq!(name_of_header("a%0Ab"), "ab");
    }
}
