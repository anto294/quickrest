//! Fuzz target: the words of a restic console command typed in the page, which the core
//! (root) runs only when check_command lets them through. Nothing may panic, and what it
//! lets through never holds, before "--", a flag that starts a program or names another
//! repository.
#![no_main]

use libfuzzer_sys::fuzz_target;

/// Flags that must never reach restic from the console, whatever their spelling.
const NEVER: [&str; 6] = [
    "--password-command",
    "--repo",
    "--repository-file",
    "--password-file",
    "rclone.program",
    "--unsafe-",
];

// ---------------------------
//   fuzz_target
// ---------------------------
fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else {
        return;
    };
    let words: Vec<String> = text.split(['\n', ' ']).map(str::to_string).collect();
    if let Ok((args, _changes)) = quickrest::console::check_command(&words) {
        // After "--" every word is an argument (a snapshot, a path), never a flag.
        for arg in args.iter().take_while(|arg| arg.as_str() != "--") {
            for flag in NEVER {
                assert!(!arg.starts_with(flag), "check_command let {arg:?} through");
            }
        }
    }
    let _ = quickrest::console::is_heavy(&words);
    let _ = quickrest::console::deletes_snapshots(&words);
});
