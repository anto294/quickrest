//! Fuzz target: the words of a restic console command typed in the page, which the core
//! (root) runs only when check_command lets them through. Nothing may panic, and what it
//! lets through never holds, before "--", a flag that starts a program or names another
//! repository.
#![no_main]

use libfuzzer_sys::fuzz_target;

/// Flags that must never reach restic from the console, whatever their spelling: those
/// that start a program, name another repository or key, or are unsafe; "-o" and
/// "--option" because their values can start one (rclone.program, sftp.command); "-r" and
/// "-p", the short --repo and --password-file.
const NEVER: [&str; 10] = [
    "--password-command",
    "--repo",
    "--repository-file",
    "--password-file",
    "--key-hint",
    "--unsafe-",
    "--option",
    "-o",
    "-r",
    "-p",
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
        // After "--" every word is an argument (a snapshot, a path), never a flag; before
        // it, a word without "-" in front is an argument too, whatever it reads, and so is
        // the word after a flag written without "=" (it may be that flag's value, as
        // "--path -o" is for restic).
        let before: Vec<&String> = args.iter().take_while(|arg| arg.as_str() != "--").collect();
        for (at, arg) in before.iter().enumerate() {
            let maybe_value = at > 0 && before[at - 1].starts_with('-') && !before[at - 1].contains('=');
            if !arg.starts_with('-') || maybe_value {
                continue;
            }
            for flag in NEVER {
                assert!(!arg.starts_with(flag), "check_command let {arg:?} through");
            }
        }
    }
    let _ = quickrest::console::is_heavy(&words);
    let _ = quickrest::console::deletes_snapshots(&words);
});
