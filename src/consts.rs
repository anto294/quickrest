//! Constants shared by the modules of quickrest.

use std::collections::HashMap;
use std::sync::LazyLock;

/// The words a true/false environment variable takes for true.
const TRUE_WORDS: [&str; 8] = ["1", "true", "yes", "on", "t", "y", "enable", "enabled"];
/// Those it takes for false.
const FALSE_WORDS: [&str; 8] = ["0", "false", "no", "off", "f", "n", "disable", "disabled"];

/// The environment of a process, read once (the core's or the gateway's).
pub type Env = HashMap<String, String>;

// ---------------------------
//   env_flag
// ---------------------------
/// Read a true/false variable of env: missing or empty is default, and a word that is neither is the safer of the two,
/// which the page says (environment::odd).
pub fn env_flag(env: &Env, name: &str, default: bool) -> bool {
    match env_text(env, name) {
        "" => default,
        text => yes_or_no(text).unwrap_or_else(|| crate::environment::safer(name)),
    }
}

// ---------------------------
//   yes_or_no
// ---------------------------
/// A word for true or for false, in capitals or not; None for any other.
pub fn yes_or_no(text: &str) -> Option<bool> {
    let is = |words: &[&str]| words.iter().any(|word| text.eq_ignore_ascii_case(word));
    is(&TRUE_WORDS).then_some(true).or_else(|| is(&FALSE_WORDS).then_some(false))
}

// ---------------------------
//   env_text
// ---------------------------
/// A variable of env, trimmed; empty when it is missing.
pub fn env_text<'a>(env: &'a Env, name: &str) -> &'a str {
    env.get(name).map_or("", |v| v.trim())
}

// ---------------------------
//   VERSION
// ---------------------------
/// The version without a leading "v": APP_VERSION in the image, the crate version otherwise, "dev" for 0.0.0.
pub static VERSION: LazyLock<String> = LazyLock::new(|| {
    if let Ok(value) = std::env::var("APP_VERSION")
        && !value.is_empty()
    {
        let bare = value
            .strip_prefix('v')
            .filter(|rest| rest.starts_with(|c: char| c.is_ascii_digit()));
        return bare.unwrap_or(&value).to_string();
    }
    match env!("CARGO_PKG_VERSION") {
        "0.0.0" => "dev".to_string(),
        version => version.to_string(),
    }
});

/// Where the configuration lives unless CONFIG_DIR says otherwise.
pub const DEFAULT_CONFIG_DIR: &str = "/config";
/// The configuration document (no secret).
pub const CONFIG_FILE: &str = "config.json";
/// The secrets: keys, backend variables, notification and health check addresses.
pub const SECRETS_FILE: &str = "secrets.json";
/// The history of the operations.
pub const HISTORY_DB: &str = "history.db";
/// The extended log of the operations.
pub const STEPS_DB: &str = "steps.db";
/// restic's cache, unless CACHE_DIR says otherwise.
pub const CACHE_DIR: &str = "cache";
/// The home of restic, rclone and ssh (known_hosts, keys), unless RESTIC_HOME says otherwise.
pub const HOME_DIR: &str = "home";
/// The hook programs the administrator placed, unless HOOKS_DIR says otherwise.
pub const HOOKS_DIR: &str = "hooks";
/// rclone's configuration, written by quickrest from the remotes.
pub const RCLONE_CONFIG: &str = "rclone/rclone.conf";
/// Temporary files of the core (a new key on its way to restic).
pub const TMP_DIR: &str = "tmp";
/// The local copies of the storage folders plans back up, unless STAGING_DIR says otherwise.
pub const STAGING_DIR: &str = "staging";
/// The files prepared for download, unless DOWNLOADS_DIR says otherwise.
pub const DOWNLOADS_DIR: &str = "downloads";
/// The gateway's own folder in the configuration folder.
pub const WEB_DIR: &str = "web";

/// The port of the web UI unless WEBUI_PORT says otherwise.
pub const DEFAULT_PORT: u16 = 28470;
/// The engine (restic with rclone built in), next to the quickrest binary unless ENGINE_BIN says otherwise.
pub const ENGINE_NAME: &str = "quickrest-engine";

/// Names of the parts, as they appear in the logs and in the API.
pub const SOURCE_QUICKREST: &str = "quickrest";
/// The scheduler's lines.
pub const SOURCE_SCHEDULER: &str = "scheduler";
/// The lines of restic runs.
pub const SOURCE_RESTIC: &str = "restic";
/// The lines of rclone runs.
pub const SOURCE_RCLONE: &str = "rclone";
/// The lines of hook programs.
pub const SOURCE_HOOK: &str = "hook";
/// The lines of the notifications.
pub const SOURCE_ALERTS: &str = "alerts";
/// The gateway's own output.
pub const SOURCE_GATEWAY: &str = "gateway";
/// The audit log of every change.
pub const SOURCE_AUDIT: &str = "audit";

/// Lines of the log buffer kept for the Logs tab.
pub const LOG_BUFFER_LINES: usize = 2000;

/// A gateway that exits is started again after this many seconds, doubled after every quick exit up to the maximum.
pub const RESTART_DELAY_MIN: f64 = 5.0;
/// The longest wait before the gateway is started again.
pub const RESTART_DELAY_MAX: f64 = 60.0;
/// A gateway that ran this long starts again from the first delay.
pub const RESTART_RESET_AFTER: f64 = 60.0;
/// A program asked to stop gets this long before SIGKILL: restic removes its lock.
pub const STOP_TIMEOUT_S: u64 = 30;

/// The user the gateway runs as unless WEBUI_USER says otherwise.
pub const DEFAULT_WEB_USER: &str = "quickrest";
/// Where the gateway finds the core's socket.
pub const CORE_SOCKET_ENV: &str = "QR_CORE_SOCKET";
/// Where the gateway keeps its own files.
pub const WEB_DIR_ENV: &str = "QR_WEB_DIR";
/// The core's socket for the command line (cli/), in CONFIG_DIR: the user the core runs as alone.
pub const COMMAND_SOCKET: &str = "cli.sock";
/// What the audit log writes as the client address of a command.
pub const COMMAND_CLIENT: &str = "the command line";
/// Set by the gateway: the user of the session.
pub const HEADER_USER: &str = "x-quickrest-user";
/// Set by the gateway: the client address.
pub const HEADER_CLIENT: &str = "x-quickrest-client";
/// A line of the gateway that starts with this goes to the audit log (who changed the people, the tokens, single sign-on; who logged in).
pub const AUDIT_PREFIX: &str = "AUDIT: ";
/// Set by the gateway: the roles of the session or token, comma separated (roles.rs).
pub const HEADER_ROLES: &str = "x-quickrest-roles";
/// Set by the gateway for a token kept to some plans: their IDs, comma separated.
pub const HEADER_PLANS: &str = "x-quickrest-plans";
/// The paths whose requests carry the password again (and a code): the keys, the recovery
/// kit, a configuration brought back, quickrest's own state taken away or brought back,
/// a copy of it removed (the copies are what undoes a mistake), the console's writes,
/// snapshots deleted, unpinned or made a plan's own, a maintenance.
pub const REAUTH_PATTERN: &str = r"^(?:/api/v1/key(?:/reveal)?|/api/v1/repos/[a-z0-9]{8}/key|/api/v1/recovery-kit|/api/v1/recovery/restore|/api/v1/state/(?:export|import)|/api/v1/state/copies/state-[0-9]{8}T[0-9]{6}Z(?:-[0-9]{1,3})?(?:/restore)?|/api/v1/update/install|/api/v1/plans/[a-z0-9]{8}/command/write|/api/v1/repos/[a-z0-9]{8}/snapshots/(?:forget|unpin|adopt)|/api/v1/repos/[a-z0-9]{8}/maintain)$";
/// Where a sealed state is brought in: a request whose body may be larger.
pub const STATE_IMPORT_PATH: &str = "/api/v1/state/import";
/// Where a configuration is brought back, with a whole recovery kit: another.
pub const RECOVERY_PATH: &str = "/api/v1/recovery/restore";
/// The largest body of STATE_IMPORT_PATH and RECOVERY_PATH.
pub const STATE_MAX_BODY: usize = 8 * 1024 * 1024;
/// Set by the gateway on a protected request another admin approved: who (four eyes).
pub const HEADER_APPROVER: &str = "x-quickrest-approved-by";
/// The core's path where the gateway asks to notify the admins of a request for approval
/// (the gateway refuses every /api/v1/approvals path from a browser: they are its own).
pub const APPROVAL_NOTICE_PATH: &str = "/api/v1/approvals/notice";
/// Set by the gateway on a request whose password (and code) it checked just now.
pub const HEADER_REAUTH: &str = "x-quickrest-reauth";

// ---------------------------
//   Tests
// ---------------------------
#[cfg(test)]
mod tests {
    /// The install guide names the files of this very release: one made without updating it
    /// would tell people to install the release before.
    #[test]
    fn install_guide_names_this_version() {
        let version = env!("CARGO_PKG_VERSION");
        let guide = include_str!("../docs/getting-started/install.md");
        for name in [
            format!("quickrest_{version}-1_amd64.deb"),
            format!("quickrest-{version}-1.x86_64.rpm"),
            format!("quickrest-{version}-1-x86_64.pkg.tar.zst"),
            format!("quickrest-v{version}-linux-x86_64.tar.gz"),
            format!("get.sh v{version}"),
            format!("quickrest:{version}"),
        ] {
            assert!(guide.contains(&name), "docs/getting-started/install.md does not name {name}");
        }
        // And no file of another release.
        let other = regex::Regex::new(r"quickrest[_-]v?(\d+\.\d+\.\d+)").unwrap();
        for found in other.captures_iter(guide) {
            assert_eq!(&found[1], version, "docs/getting-started/install.md names {}", &found[0]);
        }
    }

    /// The quick start is for who starts from nothing: what it writes in bold is what the page
    /// shows, word for word. A text changed in the page alone would leave them looking for it.
    #[test]
    fn quick_start_says_what_the_page_shows() {
        let texts: std::collections::BTreeMap<String, String> =
            serde_json::from_str(include_str!("../web/i18n/en.json")).unwrap();
        let guide = include_str!("../docs/getting-started/quick-start.md");
        let bold = regex::Regex::new(r"\*\*([^*]+)\*\*").unwrap();
        let mut names = 0;
        for found in bold.captures_iter(guide) {
            for name in found[1].trim_end_matches('.').split(" → ") {
                let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
                assert!(texts.values().any(|text| *text == name), "the page shows no {name:?}");
                names += 1;
            }
        }
        assert!(names > 20, "only {names}");
    }

    /// Where a text of the page leads to is there: a tab by the name that it has, a page of the documentation by its
    /// title or by that of a section. The README had sections that the documentation has now, and a tab had another name.
    #[test]
    fn the_texts_lead_somewhere() {
        let texts: std::collections::BTreeMap<String, String> =
            serde_json::from_str(include_str!("../web/i18n/en.json")).unwrap();
        let folder = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("docs");
        let mut titles = Vec::new();
        for part in ["admin", "getting-started", "guide", "reference"] {
            for file in std::fs::read_dir(folder.join(part)).unwrap().flatten() {
                let page = std::fs::read_to_string(file.path()).unwrap();
                let heads = page.lines().filter(|line| line.starts_with('#'));
                titles.extend(heads.map(|line| line.trim_start_matches('#').trim().to_string()));
            }
        }
        let tab = regex::Regex::new(r"([A-Z][\w-]*) tab\b").unwrap();
        let settings = regex::Regex::new(r"Settings, ([A-Z][a-z-]*(?: and [a-z]+)?)").unwrap();
        let guide = regex::Regex::new(r#"documentation(?: says how[^(]*\(([^)]+)\)|, under "([^"]+)")"#).unwrap();
        let shown = |name: &str| texts.iter().any(|(key, text)| key.contains("tab_") && text == name);
        let mut led = [0; 3];
        for (key, text) in &texts {
            assert!(!text.contains("README"), "{key}: the documentation is not in the README");
            for (at, found) in [(0, &tab), (1, &settings)] {
                for one in found.captures_iter(text) {
                    assert!(shown(&one[1]), "{key}: the page has no {:?}", &one[1]);
                    led[at] += 1;
                }
            }
            for one in guide.captures_iter(text) {
                // A page, or a page and a section of it: "Troubleshooting, A damaged repository".
                let name = one.get(1).or_else(|| one.get(2)).unwrap().as_str();
                let there = |name: &str| titles.iter().any(|title| title == name);
                let of_page = name
                    .split_once(", ")
                    .is_some_and(|(page, section)| there(page) && there(section));
                assert!(there(name) || of_page, "{key}: the documentation has no {name:?}");
                led[2] += 1;
            }
        }
        assert!(led.iter().all(|count| *count > 1), "{led:?}");
    }

    /// The page's tests run in parts on GitHub, and main asks for one check alone, by its name. It answers for all the
    /// parts, also when they were stopped: there a check that was skipped counts as one that passed.
    #[test]
    fn the_end_to_end_check_answers_for_its_parts() {
        let ci = yaml_rust2::YamlLoader::load_from_str(include_str!("../.github/workflows/ci.yml")).unwrap();
        let (check, parts) = (&ci[0]["jobs"]["e2e"], &ci[0]["jobs"]["e2e-part"]);
        assert_eq!(check["name"].as_str(), Some("End-to-end"));
        assert_eq!(check["needs"].as_str(), Some("e2e-part"));
        assert_eq!(check["if"].as_str(), Some("always()"));
        let answer = &check["steps"][0];
        assert_eq!(answer["env"]["PARTS"].as_str(), Some("${{ needs.e2e-part.result }}"));
        assert!(
            answer["run"]
                .as_str()
                .unwrap()
                .trim_end()
                .ends_with(r#"[ "$PARTS" = success ]"#)
        );
        // As many as the matrix has, whatever the numbers there: none of the tests is left out.
        let run = |step: &yaml_rust2::Yaml| step["run"].as_str().unwrap_or_default().to_string();
        let steps = parts["steps"].as_vec().unwrap();
        let tests = steps.iter().find(|step| run(step).contains("playwright test")).unwrap();
        assert!(run(tests).contains(r#"--shard="$((INDEX + 1))/$PARTS""#), "{}", run(tests));
        assert_eq!(tests["env"]["INDEX"].as_str(), Some("${{ strategy.job-index }}"));
        assert_eq!(tests["env"]["PARTS"].as_str(), Some("${{ strategy.job-total }}"));
        assert!(parts["strategy"]["matrix"]["part"].as_vec().is_some_and(|all| all.len() > 1));
    }

    /// The sandbox of the packaged service leaves a restore what it needs to put the files back as they were: any owner,
    /// and any mode. RestrictSUIDSGID refuses the whole mode of a folder that a group shares (2775), which then came back
    /// closed to everybody but its owner. The image keeps the same capabilities. CI tries it in the sandbox itself.
    #[test]
    fn a_restore_may_give_back_any_mode() {
        let unit = include_str!("../packaging/quickrest.service");
        let set: Vec<&str> = unit.lines().filter(|line| !line.starts_with('#')).collect();
        assert!(!set.iter().any(|line| line.starts_with("RestrictSUIDSGID")));
        let kept = set
            .iter()
            .find_map(|line| line.strip_prefix("CapabilityBoundingSet="))
            .unwrap();
        let compose = include_str!("../packaging/docker-compose.yml");
        let given = compose
            .lines()
            .find_map(|line| line.trim().strip_prefix("cap_add: ["))
            .unwrap();
        for capability in ["DAC_OVERRIDE", "CHOWN", "FOWNER", "FSETID"] {
            assert!(kept.split(' ').any(|one| one == format!("CAP_{capability}")), "{kept}");
            assert!(
                given.trim_end_matches(']').split(", ").any(|one| one == capability),
                "{given}"
            );
        }
    }

    /// A new install takes no login over plain HTTP: the env file of the packages and the
    /// compose file turn FORCE_HTTPS on, since the program's default stays off for the
    /// installs that are already behind a proxy speaking plain HTTP.
    #[test]
    fn new_installs_refuse_plain_http() {
        let env = include_str!("../packaging/env.example");
        assert!(env.lines().any(|line| line == "FORCE_HTTPS=true"), "packaging/env.example");
        let compose = include_str!("../packaging/docker-compose.yml");
        assert!(
            compose.lines().any(|line| line.trim() == "FORCE_HTTPS: \"true\""),
            "packaging/docker-compose.yml"
        );
    }
}
