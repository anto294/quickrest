//! Fuzz target: an encrypted rclone.conf as read from the disk. Nothing may panic, a text
//! that was not sealed with the password is never opened, and one sealed opens again whole.
#![no_main]

use libfuzzer_sys::fuzz_target;

/// The password the texts are sealed with.
const PASSWORD: &str = "fuzz-password";

// ---------------------------
//   fuzz_target
// ---------------------------
fuzz_target!(|data: &[u8]| {
    let _ = quickrest::rclone::decrypt_conf(data, PASSWORD);
    let sealed = quickrest::rclone::encrypt_conf(data, PASSWORD);
    assert_eq!(quickrest::rclone::decrypt_conf(&sealed, PASSWORD).as_deref(), Some(data));
    assert_eq!(quickrest::rclone::decrypt_conf(&sealed, "another"), None);
});
