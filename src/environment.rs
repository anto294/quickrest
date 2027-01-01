//! What is set in the environment, as who wrote it meant it.
//!
//! The settings are written by hand: in a file that systemd reads, in that of docker compose, after `docker run -e`.
//! Each has rules of its own for quotes, and none tells a name or a word with a slip in it. QuickRest cannot refuse to
//! start for that: with an update, the backups of an install that worked would stop. So quotes around a value are not
//! taken for a part of it, and a yes or a no that is neither is taken for the safer of the two. That, a name that is
//! almost one of its own, and a time zone that the system does not know are said in the log and in the page (odd).

use std::ffi::OsString;

use serde_json::{Value, json};

use crate::consts::{Env, env_text, yes_or_no};

/// Every setting that QuickRest reads, in alphabetical order. The documentation has each of them.
pub const NAMES: [&str; 64] = [
    "AUDIT_SYSLOG",
    "BACKUP_HOST",
    "BACKUP_ROOTS",
    "CACHE_DIR",
    "CONFIG_AS_CODE",
    "CONFIG_DIR",
    "DELETE_DELAY_HOURS",
    "DOCKER_SOCKET",
    "DOWNLOADS_DIR",
    "ENABLE_TLS",
    "ENGINE_BIN",
    "FORCE_HTTPS",
    "FOUR_EYES",
    "HOOKS_DIR",
    "HTTPS_PROXY",
    "HTTP_PROXY",
    "LOG_FILE",
    "METRICS_TOKEN",
    "NO_PROXY",
    "OIDC_CA_FILE",
    "OIDC_CLIENT_ID",
    "OIDC_CLIENT_SECRET",
    "OIDC_CLIENT_SECRET_FILE",
    "OIDC_GROUPS_CLAIM",
    "OIDC_ISSUER",
    "OIDC_NAME",
    "OIDC_ONLY",
    "OIDC_REDIRECT_URL",
    "OIDC_ROLES",
    "OIDC_SCOPES",
    "OIDC_USERNAME_CLAIM",
    "PODMAN_SOCKET",
    "PROTECT_SNAPSHOTS",
    "REPO_ROOTS",
    "RESTIC_HOME",
    "RESTORE_INPLACE_ROOTS",
    "RESTORE_ROOTS",
    "SECRETS_KEY",
    "STAGING_DIR",
    "STOP_CONTAINERS",
    "TLS_CERT",
    "TLS_KEY",
    "TZ",
    "UPDATE_CHECK",
    "UPDATE_FROM_UI",
    "VAULT_ADDR",
    "VAULT_AUTH_MOUNT",
    "VAULT_CACERT",
    "VAULT_NAMESPACE",
    "VAULT_ROLE_ID",
    "VAULT_SECRET_ID_FILE",
    "VAULT_TOKEN_FILE",
    "VAULT_TRANSIT_KEY",
    "VAULT_TRANSIT_MOUNT",
    "WEBUI_ALLOW",
    "WEBUI_HOST",
    "WEBUI_HOSTS",
    "WEBUI_LOCAL_LOGIN",
    "WEBUI_PASSWORD",
    "WEBUI_PORT",
    "WEBUI_RESET_2FA",
    "WEBUI_TRUSTED_PROXIES",
    "WEBUI_USER",
    "WEBUI_USERNAME",
];
/// Those that are a secret, or have one in them: never shown. Quotes may be a part of it, and are left there.
const SECRET: [&str; 3] = ["METRICS_TOKEN", "OIDC_CLIENT_SECRET", "WEBUI_PASSWORD"];
/// Those that are a yes or a no, each with the safer of the two: what a word that is neither is taken for.
const FLAGS: [(&str, bool); 10] = [
    ("ENABLE_TLS", true),
    ("FORCE_HTTPS", true),
    ("FOUR_EYES", true),
    ("OIDC_ONLY", true),
    ("PROTECT_SNAPSHOTS", true),
    ("STOP_CONTAINERS", false),
    ("UPDATE_CHECK", false),
    ("UPDATE_FROM_UI", false),
    ("WEBUI_LOCAL_LOGIN", false),
    ("WEBUI_RESET_2FA", false),
];
/// A name shorter than this is not looked at for a slip: too many are almost another.
const SHORTEST: usize = 8;
/// One slip is told in so many letters of a name, and one more in as many more.
const LETTERS_OF_A_SLIP: usize = 6;

// ---------------------------
//   read
// ---------------------------
/// The environment of this process, with the quotes taken off the settings. What is not text is left out, and said by
/// told when it is a setting: no name nor value that QuickRest knows has such letters.
pub fn read(vars: impl Iterator<Item = (OsString, OsString)>, told: &mut dyn FnMut(&str)) -> Env {
    let mut env = Env::new();
    for (name, value) in vars {
        let Ok(name) = name.into_string() else { continue };
        let known = NAMES.contains(&name.to_uppercase().as_str());
        match value.into_string() {
            Ok(value) if known && !SECRET.contains(&name.as_str()) => {
                env.insert(name, unquoted(&value).to_string());
            }
            Ok(value) => {
                env.insert(name, value);
            }
            Err(_) if known => told(&format!("{name} is not text in UTF-8: it is not read")),
            Err(_) => {}
        }
    }
    env
}

// ---------------------------
//   unquoted
// ---------------------------
/// A value without the quotes around it: docker compose, in a list, and `docker run --env-file` leave them there.
pub fn unquoted(value: &str) -> &str {
    let value = value.trim();
    ['"', '\'']
        .iter()
        .find_map(|quote| {
            value
                .strip_prefix(*quote)?
                .strip_suffix(*quote)
                .filter(|inner| !inner.contains(*quote))
        })
        .map_or(value, str::trim)
}

// ---------------------------
//   safer
// ---------------------------
/// What a setting is, that is a yes or a no and says neither.
pub fn safer(name: &str) -> bool {
    FLAGS.iter().any(|(flag, safer)| *flag == name && *safer)
}

// ---------------------------
//   odd
// ---------------------------
/// What is not as who wrote it meant it, as checks of the page (core::startup_checks). zone_known: whether the system
/// knows the time zone it was given.
pub fn odd(env: &Env, zone_known: bool) -> Vec<Value> {
    let mut found = Vec::new();
    for (name, safer) in FLAGS {
        let value = env_text(env, name);
        if !value.is_empty() && yes_or_no(value).is_none() {
            let params = json!({"name": name, "value": value, "taken": safer.to_string()});
            found.push(json!({"code": "setting_unclear", "params": params}));
        }
    }
    for name in SECRET {
        let value = env_text(env, name);
        if unquoted(value) != value {
            found.push(json!({"code": "setting_quoted", "params": {"name": name}}));
        }
    }
    let mut others: Vec<&str> = env.keys().map(String::as_str).filter(|name| !NAMES.contains(name)).collect();
    others.sort_unstable();
    for name in others {
        if let Some(meant) = meant(name) {
            found.push(json!({"code": "setting_unknown", "params": {"name": name, "meant": meant}}));
        }
    }
    let zone = env_text(env, "TZ");
    if !zone.is_empty() && !zone_known {
        let names = crate::clock::names();
        let near = nearest(zone, names.iter().map(String::as_str), 2);
        let (code, meant) = near.map_or(("zone_unknown", String::new()), |near| ("zone_slip", near.to_string()));
        found.push(json!({"code": code, "params": {"zone": zone, "meant": meant}}));
    }
    found
}

// ---------------------------
//   meant
// ---------------------------
/// The setting that a name is almost: written small, without its last letters, or with a slip or two. None for one of
/// somebody else's.
fn meant(name: &str) -> Option<&'static str> {
    let upper = name.to_uppercase();
    // The names of the proxies are read in small letters too.
    if name.len() < SHORTEST || NAMES.contains(&upper.as_str()) && name.ends_with("_proxy") {
        return None;
    }
    let begun = || NAMES.iter().find(|known| known.starts_with(&upper)).copied();
    nearest(&upper, NAMES.iter().copied(), upper.len() / LETTERS_OF_A_SLIP).or_else(begun)
}

// ---------------------------
//   nearest
// ---------------------------
/// The name that a word is, but for so many slips at most: the first of the nearest.
pub fn nearest<'a>(word: &str, names: impl Iterator<Item = &'a str>, slips: usize) -> Option<&'a str> {
    names
        .map(|name| (apart(&word.to_lowercase(), &name.to_lowercase()), name))
        .filter(|(apart, _)| *apart <= slips)
        .min_by_key(|(apart, _)| *apart)
        .map(|(_, name)| name)
}

// ---------------------------
//   apart
// ---------------------------
/// How many slips make one word of the other: a letter more, one less, another one, or two that changed places.
fn apart(one: &str, other: &str) -> usize {
    let (one, other): (Vec<char>, Vec<char>) = (one.chars().collect(), other.chars().collect());
    let mut rows = vec![(0..=other.len()).collect::<Vec<usize>>()];
    for (i, a) in one.iter().enumerate() {
        let mut row = vec![i + 1];
        for (j, b) in other.iter().enumerate() {
            let swapped = i > 0 && j > 0 && one[i - 1] == *b && other[j - 1] == *a;
            let best = (rows[i][j] + usize::from(a != b)).min(rows[i][j + 1] + 1).min(row[j] + 1);
            row.push(if swapped { best.min(rows[i - 1][j - 1] + 1) } else { best });
        }
        rows.push(row);
    }
    rows[one.len()][other.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An environment of these.
    fn env(pairs: &[(&str, &str)]) -> Env {
        let vars = pairs.iter().map(|(name, value)| ((*name).into(), (*value).into()));
        read(vars, &mut |text| panic!("{text}"))
    }

    /// The checks of an environment: each code with what it says.
    fn said(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        let text = |value: &Value| value.as_str().unwrap_or_default().to_string();
        let each = |check: &Value| {
            let params = check["params"].as_object().unwrap().values().map(text).collect::<Vec<_>>();
            (text(&check["code"]), params.join(" "))
        };
        odd(&env(pairs), true).iter().map(each).collect()
    }

    /// Quotes are of the file that a setting is written in, and never a part of it, but for a secret.
    #[test]
    fn quotes_around_a_value() {
        let given = env(&[
            ("PROTECT_SNAPSHOTS", "\"true\""),
            ("BACKUP_ROOTS", " '/srv:/home' "),
            ("WEBUI_ALLOW", "\"a\" \"b\""),
            ("BACKUP_HOST", "it's"),
            ("LOG_FILE", "\""),
            ("https_proxy", "\"http://proxy.example:3128\""),
            ("WEBUI_PASSWORD", "\"secret\""),
            ("OTHERS", "\"left\""),
        ]);
        let got = |name: &str| given[name].as_str();
        assert_eq!((got("PROTECT_SNAPSHOTS"), got("BACKUP_ROOTS")), ("true", "/srv:/home"));
        assert_eq!(
            (got("WEBUI_ALLOW"), got("BACKUP_HOST"), got("LOG_FILE")),
            ("\"a\" \"b\"", "it's", "\"")
        );
        assert_eq!(got("https_proxy"), "http://proxy.example:3128");
        assert_eq!((got("WEBUI_PASSWORD"), got("OTHERS")), ("\"secret\"", "\"left\""));
        // The one of the password is said, never the password.
        let quoted = said(&[("WEBUI_PASSWORD", "\"secret\""), ("METRICS_TOKEN", "a\"b")]);
        assert_eq!(quoted, [("setting_quoted".to_string(), "WEBUI_PASSWORD".to_string())]);
    }

    /// What is not text stops nothing: it is left out, and said when it is a setting.
    #[test]
    fn what_is_not_text_is_left_out() {
        use std::os::unix::ffi::OsStringExt as _;
        let odd = || OsString::from_vec(vec![b'a', 0xff]);
        let vars = [
            ("LESS".into(), odd()),
            ("WEBUI_PASSWORD".into(), odd()),
            (odd(), "x".into()),
            ("TZ".into(), "UTC".into()),
        ];
        let mut told = Vec::new();
        let env = read(vars.into_iter(), &mut |text| told.push(text.to_string()));
        assert_eq!((env.len(), env["TZ"].as_str()), (1, "UTC"));
        assert_eq!(told, ["WEBUI_PASSWORD is not text in UTF-8: it is not read"]);
    }

    /// A yes or a no with a slip is the safer of the two, and is told.
    #[test]
    fn a_word_that_is_neither() {
        use crate::consts::env_flag;
        for (name, safer) in FLAGS {
            for (value, taken) in [("ture", safer), ("On", true), ("OFF", false), ("\"yes\"", true), ("n", false)] {
                assert_eq!(env_flag(&env(&[(name, value)]), name, !taken), taken, "{name}={value}");
            }
            assert!(env_flag(&env(&[(name, " ")]), name, true) && !env_flag(&env(&[]), name, false));
            let told = said(&[(name, "ture"), ("TLS_KEY", "ture")]);
            assert_eq!(told, [("setting_unclear".to_string(), format!("{name} {safer} ture"))]);
        }
    }

    /// A name with a slip is told with the right one; one of somebody else's is not.
    #[test]
    fn a_name_that_is_almost_one() {
        let of = |name: &str| {
            let told = said(&[(name, "x")]).into_iter().find(|(code, _)| code == "setting_unknown");
            told.map(|(_, text)| text).unwrap_or_default()
        };
        for (name, meant) in [
            ("PROTECT_SNAPSHOT", "PROTECT_SNAPSHOTS"),
            ("protect_snapshots", "PROTECT_SNAPSHOTS"),
            ("BACKUP_ROOT", "BACKUP_ROOTS"),
            ("BAKCUP_ROOTS", "BACKUP_ROOTS"),
            ("FORCE_HTTP", "FORCE_HTTPS"),
            ("FORCE_HTPTS", "FORCE_HTTPS"),
            ("WEBUI_TRUSTED_PROXY", "WEBUI_TRUSTED_PROXIES"),
            ("WEBUI_PASSWD", "WEBUI_PASSWORD"),
            ("WEBUI_PASS", "WEBUI_PASSWORD"),
            ("OIDC_ROLE", "OIDC_ROLES"),
        ] {
            assert_eq!(of(name), format!("{meant} {name}"));
        }
        for name in [
            "LOG",
            "VAULT",
            "BACKUP",
            "PATH",
            "HOSTNAME",
            "HOME",
            "LANG",
            "LC_ALL",
            "PUID",
            "PGID",
            "UMASK",
            "USER",
            "TERM",
            "PWD",
            "SHLVL",
            "TZDIR",
            "INVOCATION_ID",
            "JOURNAL_STREAM",
            "CREDENTIALS_DIRECTORY",
            "STATE_DIRECTORY",
            "SYSTEMD_EXEC_PID",
            "NOTIFY_SOCKET",
            "MEMORY_PRESSURE_WATCH",
            "RESTIC_HOST",
            "RESTIC_REPOSITORY",
            "RESTIC_CACHE_DIR",
            "RESTIC_REST_USERNAME",
            "RCLONE_CONFIG",
            "RCLONE_CONFIG_DIR",
            "https_proxy",
            "no_proxy",
            "http_proxy",
            "APP_VERSION",
            "KUBERNETES_SERVICE_HOST",
            "QUICKREST_PORT",
            "LOG_LEVEL",
            "SUDO_COMMAND",
            "SSH_CONNECTION",
            "UPDATE_URL",
        ] {
            assert_eq!(of(name), "", "{name}");
        }
        // No setting is a slip of another.
        for name in NAMES {
            assert_eq!(of(name), "", "{name}");
        }
    }

    /// A time zone that the system does not know, with the one that was meant.
    #[test]
    fn a_zone_with_a_slip() {
        let told = |zone: &str| odd(&env(&[("TZ", zone)]), false)[0].clone();
        assert_eq!(
            told("Europe/Roma"),
            json!({"code": "zone_slip", "params": {"zone": "Europe/Roma", "meant": "Europe/Rome"}})
        );
        assert_eq!(told("Milano")["code"], "zone_unknown");
        assert!(odd(&env(&[("TZ", "Europe/Rome")]), true).is_empty() && odd(&env(&[]), false).is_empty());
    }

    /// The list is whole: what the code reads and what the documentation has are in it, and nothing else.
    #[test]
    fn every_setting_is_in_the_list() {
        use std::collections::BTreeSet;
        let known: BTreeSet<&str> = NAMES.into();
        assert!(NAMES.is_sorted() && SECRET.iter().all(|name| known.contains(name)));
        assert!(FLAGS.iter().all(|(name, _)| known.contains(name)));
        let page = include_str!("../docs/reference/environment.md");
        let rows = page
            .lines()
            .filter(|line| line.starts_with("| `"))
            .filter_map(|line| line.split('|').nth(1));
        let told: BTreeSet<&str> = rows.flat_map(|row| row.split('`').skip(1).step_by(2)).collect();
        assert_eq!(told, known);
        // Each source, as the compiler sees it: what is read from the environment by its name.
        let reads =
            regex::Regex::new(r#"(?:(?:env_text|env_flag|path_of)\(\s*&?\w+,\s*|\benv\.get\()"([A-Z][A-Z0-9_]+)""#).unwrap();
        // Of systemd, sudo and the image, what the core gives to the gateway and to restic, and a test's own.
        let not_settings = [
            "CREDENTIALS_DIRECTORY",
            "INVOCATION_ID",
            "PATH",
            "RESTIC_CACHE_DIR",
            "SUDO_USER",
            "UPDATE_URL",
        ];
        let mut found = BTreeSet::new();
        let mut left = vec![std::path::PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/src"))];
        while let Some(path) = left.pop() {
            // The tests are in files, and in folders, of that name.
            if path.ends_with("tests.rs") || path.ends_with("tests") {
                continue;
            }
            if path.is_dir() {
                left.extend(std::fs::read_dir(&path).unwrap().map(|entry| entry.unwrap().path()));
                continue;
            }
            let text = std::fs::read_to_string(&path).unwrap();
            let code = text.split("#[cfg(test)]").next().unwrap_or_default();
            found.extend(reads.captures_iter(code).map(|read| read[1].to_string()));
        }
        let unknown: Vec<&String> = found
            .iter()
            .filter(|name| !known.contains(name.as_str()) && !not_settings.contains(&name.as_str()))
            .collect();
        assert!(unknown.is_empty() && found.len() > 30, "{unknown:?} of {}", found.len());
    }
}
