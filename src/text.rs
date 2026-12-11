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
}
