//! The rclone backends a storage may use, and their options: web/providers.json.
//!
//! engine/providers.py writes that file from rclone's own description of its backends
//! (`rclone config providers`), keeping only what is safe for a configuration set from a web
//! page: no backend that wraps another remote or reads the local disk, no option that runs a
//! program, names a local file or turns a security check off. The file is embedded (assets.rs):
//! the page reads it to build its forms, and the core checks every storage against the same
//! copy, so an option the page offers is always one the core accepts, and nothing else is.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use serde::Deserialize;

use crate::assets;

/// The embedded file.
pub const FILE: &str = "providers.json";
/// The options naming a proxy, which may hold a login (user:password@host:port): one that does
/// is kept among the secrets (config::take_logins), one without is shown as any other option.
pub const PROXIES: &[&str] = &["http_proxy", "socks_proxy"];
/// The options that hold a secret and were shown as any other up to QuickRest 0.3.10 (an account's
/// key, a session, a one-time code). One given in clear, by a storage saved then or by a file, is
/// still taken, and kept among the secrets (config::take_logins).
pub const MADE_SECRET: &[&str] = &["2fa_code", "_auth_session", "auth_code", "mnemonic", "session_id"];
/// The options naming the server a storage's secrets are sent to, whatever the backend. An S3
/// provider has an address of its own, used when no endpoint is given.
pub const SERVERS: &[&str] = &[
    "api_url",
    "auth",
    "auth_url",
    "download_url",
    "endpoint",
    "host",
    "hostname",
    "ibm_iam_endpoint",
    "namenode",
    "provider",
    "satellite_address",
    "site",
    "storage_url",
    "sts_endpoint",
    "tenant_url",
    "token_url",
    "url",
];

/// The backends whose files rclone compares by their time, beside their size. Of the others it gives the time and says
/// that it is not to be compared, for it could not set it: one that changed and is as large as before is the same to it.
const TIMED: &[&str] = &[
    "azureblob",
    "azurefiles",
    "b2",
    "box",
    "dosya",
    "drive",
    "dropbox",
    "filefabric",
    "filen",
    "filescom",
    "gcs",
    "gofile",
    "hdfs",
    "hidrive",
    "iclouddrive",
    "jottacloud",
    "kdrive",
    "koofr",
    "mailru",
    "netstorage",
    "onedrive",
    "oos",
    "opendrive",
    "pcloud",
    "pixeldrain",
    "protondrive",
    "putio",
    "quatrix",
    "s3",
    "sftp",
    "sharefile",
    "smb",
    "storj",
    "swift",
    "ulozto",
    "yandex",
];
/// The servers of WebDAV of which it does, by the vendor of the storage.
const TIMED_VENDORS: &[&str] = &["fastmail", "infinitescale", "nextcloud", "owncloud", "rclone"];

// ---------------------------
//   compares_times
// ---------------------------
/// Whether rclone compares the files of a remote of this kind by their time too (TIMED). An FTP server may be asked for it or
/// not: it is taken for one that is not.
pub fn compares_times(kind: &str, options: &BTreeMap<String, String>) -> bool {
    let option = |name: &str| options.get(name).map_or("", String::as_str);
    match kind {
        "webdav" => TIMED_VENDORS.contains(&option("vendor")),
        "koofr" => option("setmtime") != "false",
        kind => TIMED.contains(&kind),
    }
}

// ---------------------------
//   Setting
// ---------------------------
/// One option of a backend, as far as the core is concerned.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Setting {
    /// Kept in the vault and never shown again.
    pub secret: bool,
    /// Written "obscured" to rclone.conf (rclone's passwords).
    pub obscure: bool,
}

// ---------------------------
//   Provider
// ---------------------------
/// One rclone backend: its options by name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Provider {
    /// The options; one name may appear several times in the file (once per S3 provider,
    /// for example): here it is secret or obscured if any of them is.
    pub options: BTreeMap<String, Setting>,
    /// Whether a person signs in to it from the page (signin.rs).
    pub sign_in: bool,
    /// What the first folder of an address on it is, when it is none to make as one likes, but one of
    /// the things the service keeps its files in ("bucket", "container", "share"); else "".
    pub first_folder: String,
    /// The values that a new storage starts with, where they are not rclone's own.
    pub presets: BTreeMap<String, String>,
}

// ---------------------------
//   Provider impl
// ---------------------------
impl Provider {
    /// The names of the options a storage may give in clear: those that hold no secret, and
    /// those that were not kept as one (MADE_SECRET).
    pub fn plain(&self) -> Vec<&str> {
        self.options
            .iter()
            .filter(|(n, o)| !o.secret || MADE_SECRET.contains(&n.as_str()))
            .map(|(n, _)| n.as_str())
            .collect()
    }

    /// Its option for a bucket or a container that is there: with it rclone takes that as it is, and does not
    /// make it first. None for a kind without one.
    pub fn there_already(&self) -> Option<&str> {
        let named = ["no_check_bucket", "no_check_container"];
        named.into_iter().find(|name| self.options.contains_key(*name))
    }

    /// The names of its secret options, and of those that may hold a secret (PROXIES).
    pub fn secrets(&self) -> Vec<&str> {
        self.options
            .iter()
            .filter(|(n, o)| o.secret || PROXIES.contains(&n.as_str()))
            .map(|(n, _)| n.as_str())
            .collect()
    }
}

/// The file's document.
#[derive(Deserialize)]
struct File {
    /// The backends.
    providers: Vec<FileProvider>,
}

/// A backend in the file.
#[derive(Deserialize)]
struct FileProvider {
    /// rclone's type.
    #[serde(rename = "type")]
    kind: String,
    /// Its options.
    options: Vec<FileOption>,
    /// Whether a person signs in to it from the page.
    #[serde(default)]
    sign_in: bool,
    /// What its first folder is (Provider::first_folder).
    #[serde(default)]
    first_folder: String,
}

/// An option in the file.
#[derive(Deserialize)]
struct FileOption {
    /// Its name.
    name: String,
    /// Whether it holds a secret.
    #[serde(default)]
    secret: bool,
    /// Whether rclone wants it obscured.
    #[serde(default)]
    obscure: bool,
    /// What a new storage starts with (Provider::presets).
    preset: Option<String>,
}

/// The backends by type, read once.
static PROVIDERS: LazyLock<BTreeMap<String, Provider>> = LazyLock::new(|| {
    let (bytes, _) = assets::get(FILE).expect("providers.json is embedded");
    let file: File = serde_json::from_slice(bytes).expect("providers.json is valid");
    let mut found = BTreeMap::new();
    for backend in file.providers {
        let mut provider = Provider {
            sign_in: backend.sign_in,
            first_folder: backend.first_folder,
            ..Provider::default()
        };
        for option in backend.options {
            if let Some(preset) = option.preset {
                provider.presets.insert(option.name.clone(), preset);
            }
            let entry = provider.options.entry(option.name).or_default();
            entry.secret |= option.secret;
            entry.obscure |= option.obscure;
        }
        found.insert(backend.kind, provider);
    }
    found
});

// ---------------------------
//   find
// ---------------------------
/// The backend of an rclone type, if a storage may use it.
pub fn find(kind: &str) -> Option<&'static Provider> {
    PROVIDERS.get(kind)
}

// ---------------------------
//   kinds
// ---------------------------
/// Every type a storage may use, sorted.
pub fn kinds() -> Vec<&'static str> {
    PROVIDERS.keys().map(String::as_str).collect()
}

// ---------------------------
//   obscured
// ---------------------------
/// Whether rclone wants the value of this option of this type obscured in its file.
pub fn obscured(kind: &str, name: &str) -> bool {
    find(kind).and_then(|p| p.options.get(name)).is_some_and(|o| o.obscure)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Of each backend it is known whether rclone compares the times of its files: one that a new rclone brings has to be
    /// looked up in its source (Precision, ModTimeNotSupported) and put on one side.
    #[test]
    fn whose_times_are_compared() {
        const UNTIMED: &[&str] = &[
            "drime",
            "fichier",
            "filelu",
            "ftp",
            "huaweidrive",
            "internxt",
            "linkbox",
            "mega",
            "pikpak",
            "premiumizeme",
            "qingstor",
            "seafile",
            "shade",
            "sia",
            "sugarsync",
            "webdav",
            "zoho",
        ];
        for kind in kinds() {
            assert_ne!(TIMED.contains(&kind), UNTIMED.contains(&kind), "{kind}");
        }
        let of = |kind: &str, option: &str, value: &str| {
            compares_times(kind, &BTreeMap::from([(option.to_string(), value.to_string())]))
        };
        assert!(of("webdav", "vendor", "nextcloud") && !of("webdav", "vendor", "other") && !of("webdav", "url", "x"));
        assert!(
            of("koofr", "email", "x")
                && !of("koofr", "setmtime", "false")
                && of("sftp", "host", "x")
                && !of("ftp", "host", "x")
        );
    }

    /// What is deleted on a new storage is gone, wherever rclone can do so: in a trash it would go on taking
    /// room. And a bucket as Google's page makes it takes what rclone writes in it.
    #[test]
    fn what_a_new_storage_starts_with() {
        let mut gone = Vec::new();
        for kind in kinds() {
            let provider = find(kind).unwrap();
            for (option, value) in [("hard_delete", "true"), ("use_trash", "false")] {
                // On Backblaze B2 restic says it itself.
                let wanted = provider.options.contains_key(option) && kind != "b2";
                let preset = provider.presets.get(option).map(String::as_str);
                assert_eq!(preset, wanted.then_some(value), "{kind}");
                gone.extend(preset.map(|_| kind));
            }
        }
        for kind in ["drive", "jottacloud", "mega", "onedrive", "pikpak", "yandex"] {
            assert!(gone.contains(&kind), "{kind}: {gone:?}");
        }
        assert_eq!(find("gcs").unwrap().presets["bucket_policy_only"], "true");
        assert!(find("s3").unwrap().presets.is_empty());
    }

    #[test]
    fn backends_and_their_options() {
        let kinds = kinds();
        for kind in [
            "s3",
            "b2",
            "sftp",
            "webdav",
            "drive",
            "onedrive",
            "smb",
            "ftp",
            "gcs",
            "azureblob",
        ] {
            assert!(kinds.contains(&kind), "{kind} is offered");
        }
        let s3 = find("s3").unwrap();
        assert!(s3.plain().contains(&"endpoint") && s3.plain().contains(&"provider"));
        assert!(s3.secrets().contains(&"secret_access_key") && s3.secrets().contains(&"access_key_id"));
        assert!(obscured("sftp", "pass") && obscured("sftp", "key_file_pass") && !obscured("sftp", "key_pem"));
        assert!(!obscured("s3", "secret_access_key") && !obscured("nothing", "pass"));
        // Where the first folder is one of the things the service keeps its files in.
        let first = |kind: &str| find(kind).unwrap().first_folder.as_str();
        assert_eq!(
            ["s3", "b2", "azureblob", "smb"].map(first),
            ["bucket", "bucket", "container", "share"]
        );
        assert_eq!(["sftp", "webdav", "drive", "azurefiles", "netstorage"].map(first), [""; 5]);
        assert_eq!(
            ["s3", "gcs", "azureblob", "b2", "smb"].map(|kind| find(kind).unwrap().there_already()),
            [
                Some("no_check_bucket"),
                Some("no_check_bucket"),
                Some("no_check_container"),
                None,
                None
            ]
        );
        // A proxy may be given in clear, or kept with its login.
        for kind in ["sftp", "ftp"] {
            let backend = find(kind).unwrap();
            for name in PROXIES {
                assert!(
                    backend.plain().contains(name) && backend.secrets().contains(name),
                    "{kind} {name}"
                );
            }
        }
        // What was shown once is a secret in every backend that has it, and is still taken in clear.
        for (kind, name) in [
            ("iclouddrive", "_auth_session"),
            ("internxt", "2fa_code"),
            ("internxt", "mnemonic"),
            ("jottacloud", "auth_code"),
            ("mega", "session_id"),
        ] {
            let backend = find(kind).unwrap();
            assert!(MADE_SECRET.contains(&name), "{name}");
            assert!(backend.secrets().contains(&name), "{kind} {name} is a secret");
            assert!(backend.plain().contains(&name), "{kind} {name} is taken in clear");
        }
        for name in MADE_SECRET {
            for (kind, backend) in PROVIDERS.iter() {
                assert!(backend.options.get(*name).is_none_or(|o| o.secret), "{kind} {name}");
            }
        }
        // Each of the names that say where a storage is belongs to a backend at least.
        for name in SERVERS {
            assert!(PROVIDERS.values().any(|p| p.plain().contains(name)), "{name}");
        }
    }

    #[test]
    fn nothing_unsafe() {
        for kind in [
            "local", "alias", "union", "crypt", "combine", "chunker", "cache", "hasher", "memory", "http",
        ] {
            assert!(find(kind).is_none(), "{kind} is not offered");
        }
        for (kind, provider) in PROVIDERS.iter() {
            for name in provider.options.keys() {
                assert!(
                    !(name == "ssh"
                        || name.ends_with("_command")
                        || name.ends_with("_file")
                        || name.ends_with("_dir")
                        || name.contains("no_check_certificate")
                        || name.contains("insecure")),
                    "{kind}: {name} is offered"
                );
            }
        }
    }

    #[test]
    fn every_kind_has_a_grade_in_the_docs() {
        let doc = include_str!("../docs/guide/storages.md");
        let (_, doc) = doc
            .split_once("## Every kind")
            .expect("docs/guide/storages.md lists every kind");
        for kind in kinds().into_iter().chain(["local", "rest"]) {
            let row = doc
                .lines()
                .find(|line| line.contains(&format!("(`{kind}`) |")))
                .unwrap_or_else(|| panic!("{kind} is not in docs/guide/storages.md"));
            let grade = row.split('|').nth(2).map(str::trim);
            assert!(matches!(grade, Some("A" | "B" | "C" | "D")), "{kind} has no grade");
        }
    }
}
