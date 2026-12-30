//! Texts that reach a file, a command line, a log or a person: printable, one line, short.

use std::sync::LazyLock;

use regex::Regex;

// ---------------------------
//   printable
// ---------------------------
/// Whether every character can be shown: no control character, no line or paragraph
/// separator, no space but the plain one, and no invisible formatting character (zero
/// width, bidirectional overrides) that would make a name look like another.
pub fn printable(text: &str) -> bool {
    text.chars().all(visible)
}

/// Whether one character can be shown (printable).
fn visible(c: char) -> bool {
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
}

// ---------------------------
//   for_terminal
// ---------------------------
/// Text as a terminal may show it, on one line: whatever could act on it or mislead who reads
/// (control characters, line breaks, invisible formatting) written by escape. A file name is
/// chosen by whoever makes the file: one with an escape sequence in it would move the cursor of
/// root's terminal, change its title or write over the lines above. The other spaces and the
/// characters of private use, which file names do hold, do no harm and stay: a name shown can
/// be copied into the next command.
pub fn for_terminal(text: &str, escape: impl Fn(char) -> String) -> std::borrow::Cow<'_, str> {
    let harmless = |c: char| {
        let breaks = c.is_control() || matches!(c, '\u{2028}' | '\u{2029}');
        visible(c) || (c.is_whitespace() && !breaks) || matches!(c, '\u{E000}'..='\u{F8FF}')
    };
    if text.chars().all(harmless) {
        return std::borrow::Cow::Borrowed(text);
    }
    let mut shown = String::with_capacity(text.len() + 8);
    for c in text.chars() {
        if harmless(c) {
            shown.push(c);
        } else {
            shown.push_str(&escape(c));
        }
    }
    std::borrow::Cow::Owned(shown)
}

// ---------------------------
//   multiline
// ---------------------------
/// Whether a character ends a line: a line feed, a carriage return, a vertical tab, a form
/// feed, a next line, or a line or paragraph separator (the line breaks of Unicode).
pub fn line_break(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\u{0B}' | '\u{0C}' | '\u{85}' | '\u{2028}' | '\u{2029}')
}

/// Whether a text holds a line break: in a file of one value per line, it would be more lines.
pub fn multiline(text: &str) -> bool {
    text.contains(line_break)
}

// ---------------------------
//   one_line
// ---------------------------
/// Text as one line of a log: every control character and line separator written as its
/// escape (a line break as \n), so nothing in it can start a line of its own. A line that
/// started by itself could pass for another entry: an audit line nobody wrote.
pub fn one_line(text: &str) -> std::borrow::Cow<'_, str> {
    let breaks = |c: char| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}');
    if !text.contains(breaks) {
        return std::borrow::Cow::Borrowed(text);
    }
    let mut line = String::with_capacity(text.len() + 8);
    for c in text.chars() {
        if breaks(c) {
            line.extend(c.escape_default());
        } else {
            line.push(c);
        }
    }
    std::borrow::Cow::Owned(line)
}

// ---------------------------
//   clip
// ---------------------------
/// At most limit characters of text, for a log line or an error parameter.
pub fn clip(text: &str, limit: usize) -> String {
    text.chars().take(limit).collect()
}

// ---------------------------
//   reason
// ---------------------------
/// The longest reason of a failure that is shown beside its words.
const REASON_MAX: usize = 300;
/// What rclone and restic write before what matters: who relays the line, the date, the level, the step
/// that failed, the file of the repository that it was for.
static BEFORE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r#"^(?:(?:rclone|Fatal|last error was|error in ListJSON|NewFs|Create repo failed to Mkdir): "#,
        r#"|\d{4}/\d\d/\d\d \d\d:\d\d:\d\d |(?:ERROR|CRITICAL|NOTICE|INFO|DEBUG) ?: "#,
        r#"|Failed to [a-z]+(?: with \d+ errors)?: |Failed to create file system for "[^"]*": "#,
        r#"|(?:config|data|index|keys|locks|snapshots)(?:/[0-9a-f]*)*: |Post request (?:put|rcat) error: )+"#
    ))
    .expect("a valid pattern")
});
/// A line of rclone's log, that restic may have passed on.
static LOGGED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(?:rclone: )?\d{4}/\d\d/\d\d ").expect("a valid pattern"));
/// The numbers of an answer of S3, which say something to its own support alone.
static ANSWER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"https response error StatusCode: (\d+), RequestID: [^,]*,(?: HostID: [^,]*,)? ").expect("a valid pattern")
});

/// The line that says why, of all that rclone or restic wrote as they failed: the last one of rclone's
/// log (what follows it are the details of a service's answer, and restic knows only that it failed),
/// else the error that restic ended with, else the last line.
pub fn telling(said: &str) -> &str {
    let lines: Vec<&str> = said.lines().map(str::trim).filter(|line| !line.is_empty()).collect();
    let logged = lines.iter().rfind(|line| LOGGED.is_match(line));
    let fatal = || lines.iter().find(|line| line.starts_with("Fatal: "));
    logged.or_else(fatal).or(lines.last()).copied().unwrap_or_default()
}

/// What matters of a line of rclone's or restic's.
fn matters(line: &str) -> String {
    ANSWER.replace_all(BEFORE.replace(line, "").as_ref(), "$1, ").into_owned()
}

/// A text on one line, of so many characters at most: one that was longer says so.
fn shortened(text: &str, limit: usize) -> String {
    let line = one_line(text.trim());
    let mut short = clip(&line, limit);
    if short.len() < line.len() {
        short.push('…');
    }
    short
}

/// Why something failed, as rclone or restic say it (telling), in one short line for a person.
pub fn reason(said: &str) -> String {
    shortened(&matters(telling(said)), REASON_MAX)
}

/// Why an operation ended as it did, in one line of so many characters at most: what matters of what rclone or restic
/// wrote, and what QuickRest says itself as it is, where "data: " is the name of a container and no part of a repository.
pub fn why(said: &str, limit: usize) -> String {
    let theirs = |line: &str| line.starts_with("Fatal: ") || LOGGED.is_match(line);
    let line = telling(said);
    if said.lines().any(|line| theirs(line.trim())) {
        shortened(&matters(line), limit)
    } else {
        shortened(line, limit)
    }
}

// ---------------------------
//   size
// ---------------------------
/// So many bytes for a person to read, as the page writes them: "812 B", "1.4 GiB".
#[allow(clippy::cast_precision_loss)]
pub fn size(bytes: u64) -> String {
    let mut left = bytes as f64;
    for unit in ["B", "KiB", "MiB", "GiB", "TiB"] {
        if left < 1024.0 || unit == "TiB" {
            return if unit == "B" {
                format!("{bytes} B")
            } else {
                format!("{left:.1} {unit}")
            };
        }
        left /= 1024.0;
    }
    unreachable!("the last unit takes any number")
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

    /// What a terminal is shown: nothing that acts on it or misleads, and the rest as it is.
    #[test]
    fn terminals_get_no_sequence() {
        let shown = |text: &str| for_terminal(text, |c| format!("<{:x}>", u32::from(c))).into_owned();
        assert_eq!(
            shown("a b/\u{e9}\u{a0}c\u{202f}d\u{f022}\u{1f600}"),
            "a b/\u{e9}\u{a0}c\u{202f}d\u{f022}\u{1f600}"
        );
        assert_eq!(shown("a\u{1b}[2J\r\n\u{9b}m\u{7f}"), "a<1b>[2J<d><a><9b>m<7f>");
        assert_eq!(shown("x\u{202e}y\u{200b}z\u{2028}"), "x<202e>y<200b>z<2028>");
    }

    #[test]
    fn printable_texts() {
        assert!(printable("Backup di casa – ok ✓"));
        assert!(!printable("a\nb"));
        assert!(!printable("a\tb"));
        assert!(!printable("evil\u{202E}txt"));
        assert!(!printable("zero\u{200B}width"));
        assert_eq!(clip("àbcdef", 3), "àbc");
        assert_eq!(one_line("Backup di casa – ok ✓"), "Backup di casa – ok ✓");
        assert_eq!(one_line("a\nAUDIT: b\r\u{1b}[0m"), "a\\nAUDIT: b\\r\\u{1b}[0m");
        assert_eq!(one_line("a\u{2028}b\u{85}c"), "a\\u{2028}b\\u{85}c");
    }

    #[test]
    fn texts_of_more_than_one_line() {
        for text in [
            "a\nb",
            "a\r\nb",
            "a\rb",
            "a\n",
            "a\u{0B}b",
            "a\u{0C}b",
            "a\u{85}b",
            "a\u{2028}b",
            "a\u{2029}b",
        ] {
            assert!(multiline(text), "{text:?}");
        }
        for text in ["", "one line", "a\tb", "a\\nb", "é ✓ 名前"] {
            assert!(!multiline(text), "{text:?}");
        }
    }

    #[test]
    fn a_reason_is_the_line_that_says_why() {
        // As rclone and restic wrote them, asked for what cannot be, on servers of each kind.
        for (said, why) in [
            (
                "2026/12/27 19:32:33 NOTICE: Failed to lsjson with 2 errors: last error was: error in ListJSON: operation error S3: \
                 ListBuckets, https response error StatusCode: 403, RequestID: 8A88, HostID: OEE4==, api error AccessDenied: No.",
                "operation error S3: ListBuckets, 403, api error AccessDenied: No.",
            ),
            (
                "2026/12/27 19:17:21 CRITICAL: Failed to create file system for \"q2npifaz:\": NewFs: failed to make FTP \
                 connection to \"nas:21\": 530 \"Login incorrect.\"",
                "failed to make FTP connection to \"nas:21\": 530 \"Login incorrect.\"",
            ),
            (
                "rclone: 2026/12/27 19:15:26 ERROR : Create repo failed to Mkdir: mkdir \"/documents\" failed: permission denied\n\
                 Fatal: Fatal: create repository at rclone:s4j8l4bq:documents failed: unexpected HTTP response (500)",
                "mkdir \"/documents\" failed: permission denied",
            ),
            (
                "rclone: 2026/12/27 19:23:16 ERROR : keys: error listing: directory not found\n\
                 rclone: 2026/12/27 19:23:20 ERROR : keys/18bc5921: Post request rcat error: update stor: 553 \"No.\"\n\
                 Save(<key/18bc5921f1>) returned error, retrying after 748.049662ms: unexpected HTTP response (500)",
                "update stor: 553 \"No.\"",
            ),
            // The details of Google's answer come after the line that says why.
            (
                "2026/12/27 12:00:00 CRITICAL: Failed to create file system for \"d:\": googleapi: Error 403: no access.\n\
                 Details:\n[\n  {}\n]",
                "googleapi: Error 403: no access.",
            ),
            (
                "Fatal: unable to open config file: EOF\nIs there a repository at the following location?\nrest:http://nas/a/",
                "unable to open config file: EOF",
            ),
            ("it broke\nand said so", "and said so"),
            ("\n\n", ""),
            ("", ""),
        ] {
            assert_eq!(reason(said), why);
        }
        for (said, told) in [
            (
                "data: port is already allocated; db: gone",
                "data: port is already allocated; db: gone",
            ),
            ("Missing: /srv/docs\n", "Missing: /srv/docs"),
            (
                "locks: denied\nFatal: keys/0a1b: open /srv/x: no space left",
                "open /srv/x: no space left",
            ),
            ("rclone: 2026/12/29 10:00:00 ERROR : a.txt: denied\nand more", "a.txt: denied"),
            ("", ""),
        ] {
            assert_eq!(why(said, 100), told);
        }
        assert_eq!(why(&"é".repeat(400), 9), format!("{}…", "é".repeat(9)));
        let long = reason(&"é".repeat(400));
        assert_eq!((long.chars().count(), long.ends_with("é…")), (REASON_MAX + 1, true));
        assert_eq!(reason("a tab\there"), "a tab\\there");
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
