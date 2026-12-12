//! Fuzz target: the paths typed for a plan's folders and a local repository, which decide
//! what the core (root) reads and writes. Nothing may panic, and a path taken is absolute,
//! has no "." nor ".." part and no control character, and stays within the roots it is in.
#![no_main]

use libfuzzer_sys::fuzz_target;

/// The roots the paths are checked against.
const ROOTS: [&str; 2] = ["/srv", "/mnt/data"];

// ---------------------------
//   fuzz_target
// ---------------------------
fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else {
        return;
    };
    if let Some(clean) = quickrest::config::clean_path(text) {
        assert!(clean.starts_with('/'), "{clean:?} is not absolute");
        assert!(!clean.split('/').any(|part| part == "." || part == ".."), "{clean:?} climbs");
        assert!(!clean.chars().any(char::is_control), "{clean:?} has a control character");
        if quickrest::config::within(&clean, &ROOTS) {
            assert!(
                ROOTS
                    .iter()
                    .any(|root| clean == *root || clean.starts_with(&format!("{root}/"))),
                "{clean:?} taken as within {ROOTS:?}"
            );
        }
    }
    let _ = quickrest::config::check_source_path(text);
    let _ = quickrest::config::check_repo_path(text);
    let _ = quickrest::config::clock_minutes(text);
});
