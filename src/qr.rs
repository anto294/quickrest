//! QR codes, as SVG pictures for the page: the address an authenticator app takes for the
//! second factor, to scan with a phone.
//!
//! The code is made here, never by an outside service: what it holds is a secret. It is
//! drawn dark on white, with the quiet zone of four modules the standard asks for around it,
//! whatever the page's theme: a reader may not take a light code on dark.

use std::fmt::Write as _;

use base64::Engine as _;
use qrcodegen::{QrCode, QrCodeEcc};

/// Modules of white around the code: the standard's quiet zone.
const QUIET: i32 = 4;
/// Pixels of a module at the picture's own size (the page may show it larger).
const MODULE_PIXELS: i32 = 4;
/// The start of the data: address of an SVG picture written in base64.
const DATA_PREFIX: &str = "data:image/svg+xml;base64,";

// ---------------------------
//   svg
// ---------------------------
/// The QR code of text as an SVG document, or None when text is too long for one. Its error
/// correction is M (a code still reads with 15 % of it lost), more when that fits in the same
/// size; each run of dark modules in a row is one rectangle of its path.
pub fn svg(text: &str) -> Option<String> {
    let code = QrCode::encode_text(text, QrCodeEcc::Medium).ok()?;
    let width = code.size();
    let mut path = String::new();
    for y in 0..width {
        let mut x = 0;
        while x < width {
            if code.get_module(x, y) {
                let start = x;
                while x < width && code.get_module(x, y) {
                    x += 1;
                }
                let _ = write!(path, "M{},{}h{}v1h-{}z", start + QUIET, y + QUIET, x - start, x - start);
            } else {
                x += 1;
            }
        }
    }
    let side = width + 2 * QUIET;
    let pixels = side * MODULE_PIXELS;
    Some(format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{pixels}\" height=\"{pixels}\" viewBox=\"0 0 {side} {side}\" \
         shape-rendering=\"crispEdges\"><rect width=\"{side}\" height=\"{side}\" fill=\"#fff\"/>\
         <path fill=\"#000\" d=\"{path}\"/></svg>"
    ))
}

// ---------------------------
//   data_url
// ---------------------------
/// The QR code of text as the data: address of its SVG document, for a picture of the page
/// (its Content Security Policy takes data: pictures), or None when text is too long for one.
pub fn data_url(text: &str) -> Option<String> {
    svg(text).map(|svg| format!("{DATA_PREFIX}{}", base64::engine::general_purpose::STANDARD.encode(svg)))
}

#[cfg(test)]
pub mod tests {
    //! Tests, and the reader of QR codes the tests of other modules use.
    use super::*;
    use regex::Regex;

    /// Pixels of a module when a code is read back.
    const READ_SCALE: usize = 4;

    /// The side of an SVG document of svg(), in modules (its quiet zone too).
    fn side_of(svg: &str) -> Option<usize> {
        let found = Regex::new(r#"viewBox="0 0 (\d+) (\d+)""#).unwrap().captures(svg)?;
        if found[1] != found[2] {
            return None;
        }
        found[1].parse().ok()
    }

    /// The rectangles of an SVG document of svg(): x, y and length in modules.
    fn runs_of(svg: &str) -> Vec<(usize, usize, usize)> {
        let pattern = Regex::new(r"M(\d+),(\d+)h(\d+)v1h-(\d+)z").unwrap();
        pattern
            .captures_iter(svg)
            .map(|found| {
                assert_eq!(found[3], found[4], "a rectangle goes back where it started");
                (
                    found[1].parse().unwrap(),
                    found[2].parse().unwrap(),
                    found[3].parse().unwrap(),
                )
            })
            .collect()
    }

    /// The text an SVG document of svg() holds, read as a camera would: its rectangles put
    /// back in pixels, then found and decoded by a QR reader of its own (rqrr, not the library
    /// that made the code). None when nothing can be read.
    pub fn read(svg: &str) -> Option<String> {
        let side = side_of(svg)?;
        let mut dark = vec![false; side * side];
        for (x, y, length) in runs_of(svg) {
            for module in x..x + length {
                *dark.get_mut(y * side + module)? = true;
            }
        }
        let pixels = side * READ_SCALE;
        let mut image = rqrr::PreparedImage::prepare_from_greyscale(pixels, pixels, |x, y| {
            if dark[(y / READ_SCALE) * side + x / READ_SCALE] {
                0
            } else {
                255
            }
        });
        let grids = image.detect_grids();
        let (_, text) = grids.first()?.decode().ok()?;
        Some(text)
    }

    /// The text of a data: address of data_url(), read as read() does.
    pub fn read_data_url(url: &str) -> Option<String> {
        let encoded = url.strip_prefix(DATA_PREFIX)?;
        let svg = base64::engine::general_purpose::STANDARD.decode(encoded).ok()?;
        read(&String::from_utf8(svg).ok()?)
    }

    /// What a code holds reads back the same with another reader, small or large.
    #[test]
    fn a_code_reads_back_as_its_text() {
        let secret = crate::totp::new_secret();
        for text in [
            crate::totp::uri(&secret, "admin", "QuickRest"),
            // A long name, not only of ASCII letters: a larger code.
            crate::totp::uri(&secret, &"élan-über ßpecial ".repeat(8), "QuickRest"),
            "x".to_string(),
        ] {
            let drawn = svg(&text).unwrap();
            assert_eq!(read(&drawn).as_deref(), Some(text.as_str()), "{text}");
            assert_eq!(read_data_url(&data_url(&text).unwrap()).as_deref(), Some(text.as_str()));
        }
    }

    /// Dark on white, nothing in the quiet zone, a size of the standard's.
    #[test]
    fn a_code_is_dark_on_white_with_its_quiet_zone() {
        let drawn = svg("otpauth://totp/QuickRest%3Aadmin?secret=ABCDEFGH").unwrap();
        let side = side_of(&drawn).unwrap();
        let quiet = usize::try_from(QUIET).unwrap();
        // A code is 17 + 4 × its version modules wide.
        assert_eq!((side - 2 * quiet - 17) % 4, 0, "{side}");
        assert!(drawn.contains(&format!("<rect width=\"{side}\" height=\"{side}\" fill=\"#fff\"/>")));
        // The finder pattern at the top left starts four modules in, with seven dark ones.
        assert!(drawn.contains("<path fill=\"#000\" d=\"M4,4h7v1h-7z"), "{drawn}");
        let runs = runs_of(&drawn);
        assert!(!runs.is_empty());
        for (x, y, length) in runs {
            assert!(
                x >= quiet && y >= quiet && y < side - quiet && x + length <= side - quiet,
                "{x} {y} {length}"
            );
        }
        let pixels = side * usize::try_from(MODULE_PIXELS).unwrap();
        assert!(drawn.starts_with(&format!(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{pixels}\" height=\"{pixels}\""
        )));
    }

    /// A text too long for a code has none.
    #[test]
    fn too_long_a_text_has_no_code() {
        assert_eq!(svg(&"x".repeat(3000)), None);
        assert_eq!(data_url(&"x".repeat(3000)), None);
    }
}
