//! Embed the files of web/ (the page, its scripts, styles and translations) in the binary.
//!
//! The gateway serves them from memory only: no path of a request ever reaches the file
//! system, and the binary alone is the whole program. Each file gets an entity tag from
//! a hash of its bytes, so a browser revalidates cheaply after an update.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::{env, fs};

// ---------------------------
//   main
// ---------------------------
/// Write `$OUT_DIR/assets.rs`: a sorted table of (served name, bytes, entity tag).
fn main() {
    let root = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("set by cargo")).join("web");
    println!("cargo:rerun-if-changed={}", root.display());
    let mut files = Vec::new();
    collect(&root, &root, &mut files);
    files.sort();
    let mut out = String::from("/// The embedded files of web/: (path under /static/, bytes, entity tag).\n");
    out.push_str("pub static ASSETS: &[(&str, &[u8], &str)] = &[\n");
    for (name, path) in &files {
        println!("cargo:rerun-if-changed={}", path.display());
        let bytes = fs::read(path).expect("readable asset");
        writeln!(
            out,
            "    ({name:?}, include_bytes!({:?}), \"\\\"{:016x}\\\"\"),",
            path.display().to_string(),
            fnv(&bytes)
        )
        .expect("writing to a String");
    }
    out.push_str("];\n");
    fs::write(
        PathBuf::from(env::var("OUT_DIR").expect("set by cargo")).join("assets.rs"),
        out,
    )
    .expect("writable OUT_DIR");
}

// ---------------------------
//   collect
// ---------------------------
/// Every regular file under folder, with its path relative to root ("/"-separated).
fn collect(root: &Path, folder: &Path, files: &mut Vec<(String, PathBuf)>) {
    for entry in fs::read_dir(folder).expect("readable web folder") {
        let path = entry.expect("readable entry").path();
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        if name.starts_with('.') {
            continue;
        }
        if path.is_dir() {
            // A file added to a subfolder changes the subfolder, not web/.
            println!("cargo:rerun-if-changed={}", path.display());
            collect(root, &path, files);
        } else if path.is_file() {
            let relative = path
                .strip_prefix(root)
                .expect("under root")
                .to_string_lossy()
                .replace('\\', "/");
            files.push((relative, path));
        }
    }
}

// ---------------------------
//   fnv
// ---------------------------
/// FNV-1a, 64 bits: enough to tell two versions of a file apart.
fn fnv(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3)
    })
}
