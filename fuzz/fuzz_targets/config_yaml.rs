//! Fuzz target: a configuration-as-code file, YAML read into JSON. Nothing may panic, hang
//! or fill the memory (aliases are refused for that).
#![no_main]

use libfuzzer_sys::fuzz_target;

// ---------------------------
//   fuzz_target
// ---------------------------
fuzz_target!(|data: &[u8]| {
    if let Ok(text) = std::str::from_utf8(data) {
        let _ = quickrest::declared::parse(text);
    }
});
