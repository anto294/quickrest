//! rclone: write rclone.conf from the remotes of the configuration, and test a remote.
//!
//! restic reaches an "rclone:name:path" repository by starting rclone, which reads
//! rclone.conf (RCLONE_CONFIG in restic's environment). That file is quickrest's: it is
//! written whole from the configuration (config::Remote, the vault's secret values), root's,
//! mode 0600. Section names and option names come from fixed lists, and values are one
//! printable line each (config.rs), so none can open a section or add an option of its own.
//!
//! rclone refreshes OAuth tokens and writes the new one back into the file. A write of the
//! file keeps the token found there for a remote whose token was not changed in the page:
//! the vault's may be older, and an old refresh token can be refused.
//!
//! The sftp type always gets known_hosts_file (the known_hosts of quickrest's home): without
//! it rclone accepts any host key. A host must be added there before its remote can work.
//!
//! A Jottacloud remote signs in with a single-use personal login token, which rclone takes
//! only in its own setup: jottacloud_login runs that setup in a file of its own, with the
//! token on stdin (never in a command line), and returns the OAuth token it got. Every
//! Jottacloud section gets configVersion 1, the version of that sign-in.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::PathBuf;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;

use crate::config::Remote;
use crate::procs::{Running, new_session};
use crate::providers;
use crate::storage;

/// A run of rclone takes at most this long.
const RUN_TIMEOUT: Duration = Duration::from_secs(60);
/// The name of the OAuth token option.
pub const TOKEN: &str = "token";
/// The output of rclone kept at most.
const OUTPUT_LIMIT: u64 = 4 * 1024 * 1024;
/// The page's option holding a Jottacloud personal login token: exchanged, never kept.
pub const LOGIN_TOKEN: &str = "login_token";
/// The rclone type that signs in with a login token.
pub const JOTTACLOUD: &str = "jottacloud";
/// The options a Jottacloud sign-in sets, kept from its section.
const LOGIN_KEPT: [&str; 3] = [TOKEN, "tokenURL", "client_id"];
/// The longest login token taken.
const LOGIN_TOKEN_LIMIT: usize = 8192;

// ---------------------------
//   RcloneError
// ---------------------------
/// rclone failed; code is error.<code> of the page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RcloneError {
    /// What went wrong (it may hold a secret: redact it before logging).
    pub text: String,
    /// The page's code.
    pub code: &'static str,
}

// ---------------------------
//   RcloneError impl
// ---------------------------
impl RcloneError {
    /// An error with a code.
    fn new(text: impl Into<String>, code: &'static str) -> Self {
        Self { text: text.into(), code }
    }
}

// ---------------------------
//   RcloneError Display
// ---------------------------
impl std::fmt::Display for RcloneError {
    /// The text.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.text)
    }
}

// ---------------------------
//   Rclone
// ---------------------------
/// Run the rclone program with the environment of the core's restic runs.
pub struct Rclone {
    /// The program.
    binary: String,
    /// The arguments before every command ("rclone" for the engine).
    prefix: Vec<String>,
    /// The base environment (it names conf as RCLONE_CONFIG).
    env: BTreeMap<String, String>,
    /// rclone.conf.
    pub conf: PathBuf,
    /// The known_hosts every sftp remote checks host keys against.
    known_hosts: PathBuf,
}

// ---------------------------
//   Rclone impl
// ---------------------------
impl Rclone {
    /// Run binary with env; conf is rclone.conf, known_hosts the file of the sftp remotes.
    pub fn new(binary: &str, env: BTreeMap<String, String>, conf: PathBuf, known_hosts: PathBuf) -> Self {
        Self {
            binary: binary.to_string(),
            prefix: Vec::new(),
            env,
            conf,
            known_hosts,
        }
    }

    /// Run rclone through the engine binary: "<engine> rclone ...".
    #[must_use]
    pub fn engine(mut self) -> Self {
        self.prefix = vec!["rclone".into()];
        self
    }

    /// Run rclone: its exit code, stdout and stderr.
    async fn run(&self, args: &[&str], stdin: Option<&[u8]>) -> Result<(i32, String, String), RcloneError> {
        self.run_with(args, stdin, &[]).await
    }

    /// Run rclone with more environment variables: its exit code, stdout and stderr.
    async fn run_with(
        &self,
        args: &[&str],
        stdin: Option<&[u8]>,
        more_env: &[(&str, &str)],
    ) -> Result<(i32, String, String), RcloneError> {
        let mut command = Command::new(&self.binary);
        command
            .args(&self.prefix)
            .args(args)
            .env_clear()
            .envs(self.env.clone())
            .envs(more_env.iter().copied())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .current_dir("/");
        new_session(&mut command);
        if stdin.is_some() {
            command.stdin(std::process::Stdio::piped());
        }
        let mut running = Running::new(
            command
                .spawn()
                .map_err(|err| RcloneError::new(format!("cannot run rclone: {err}"), "rclone_missing"))?,
        );
        let input = running.child().stdin.take();
        let mut stdout = running.child().stdout.take().expect("piped").take(OUTPUT_LIMIT);
        let mut stderr = running.child().stderr.take().expect("piped").take(OUTPUT_LIMIT);
        let work = async {
            if let (Some(mut pipe), Some(data)) = (input, stdin) {
                let _ = pipe.write_all(data).await;
                drop(pipe);
            }
            let (mut out, mut err) = (Vec::new(), Vec::new());
            let _ = tokio::join!(stdout.read_to_end(&mut out), stderr.read_to_end(&mut err));
            let status = running.wait().await;
            (status, out, err)
        };
        match tokio::time::timeout(RUN_TIMEOUT, work).await {
            Ok((Ok(status), out, err)) => Ok((
                status.code().unwrap_or(-1),
                String::from_utf8_lossy(&out).into_owned(),
                String::from_utf8_lossy(&err).into_owned(),
            )),
            Ok((Err(err), _, _)) => Err(RcloneError::new(err.to_string(), "rclone_failed")),
            Err(_) => Err(RcloneError::new("rclone did not answer in time", "rclone_timeout")),
        }
    }

    /// The value as rclone wants a password in its file ("rclone obscure"), read from stdin, never the command line.
    pub async fn obscure(&self, value: &str) -> Result<String, RcloneError> {
        let (code, out, _) = self.run(&["obscure", "-"], Some(value.as_bytes())).await?;
        let out = out.trim();
        if code != 0 || out.is_empty() {
            return Err(RcloneError::new("rclone obscure failed", "rclone_failed"));
        }
        Ok(out.to_string())
    }

    /// Write rclone.conf for remotes; secrets: remote ID -> secret option -> value; changed_tokens: remote IDs whose token the page set.
    pub async fn write(
        &self,
        remotes: &[Remote],
        secrets: &BTreeMap<String, BTreeMap<String, String>>,
        changed_tokens: &BTreeSet<String>,
    ) -> Result<(), RcloneError> {
        let kept = self.tokens();
        let mut text = String::new();
        for remote in remotes {
            let mut section: BTreeMap<String, String> = remote.options.clone();
            section.insert("type".into(), remote.kind.clone());
            for (name, value) in secrets.get(&remote.id).into_iter().flatten() {
                let value = if providers::obscured(&remote.kind, name) {
                    self.obscure(value).await?
                } else {
                    value.clone()
                };
                section.insert(name.clone(), value);
            }
            if !changed_tokens.contains(&remote.id)
                && section.contains_key(TOKEN)
                && let Some(token) = kept.get(&remote.name)
            {
                section.insert(TOKEN.into(), token.clone());
            }
            if remote.kind == "sftp" {
                section.insert("known_hosts_file".into(), self.known_hosts.to_string_lossy().into_owned());
            }
            if remote.kind == JOTTACLOUD {
                section.insert("configVersion".into(), "1".into());
            }
            let _ = writeln!(text, "[{}]", remote.name);
            for (key, value) in section {
                let _ = writeln!(text, "{key} = {value}");
            }
            text.push('\n');
        }
        let conf = self.conf.clone();
        tokio::task::spawn_blocking(move || storage::write_atomic(&conf, text.as_bytes()))
            .await
            .map_err(|err| RcloneError::new(err.to_string(), "save_failed"))?
            .map_err(|err| RcloneError::new(err.to_string(), "save_failed"))
    }

    /// The OAuth token of each remote in the current file (rclone may have refreshed them).
    pub fn tokens(&self) -> BTreeMap<String, String> {
        let Ok(Some(data)) = storage::read_small(&self.conf, OUTPUT_LIMIT) else {
            return BTreeMap::new();
        };
        let mut tokens = BTreeMap::new();
        let mut section = String::new();
        for line in String::from_utf8_lossy(&data).lines() {
            let line = line.trim();
            if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
                section = name.to_string();
            } else if let Some((key, value)) = line.split_once('=')
                && key.trim() == TOKEN
                && !value.trim().is_empty()
                && !section.is_empty()
            {
                tokens.insert(section.clone(), value.trim().to_string());
            }
        }
        tokens
    }

    /// List the top of a remote: an error when rclone cannot reach it.
    pub async fn test(&self, remote: &Remote) -> Result<(), RcloneError> {
        let target = format!("{}:", remote.name);
        let (code, _, err) = self
            .run(
                &[
                    "lsjson",
                    "--max-depth=1",
                    "--dirs-only",
                    "--low-level-retries=1",
                    "--retries=1",
                    &target,
                ],
                None,
            )
            .await?;
        if code != 0 {
            let last = err
                .trim()
                .lines()
                .last()
                .map_or_else(|| format!("rclone exited with code {code}"), str::to_string);
            return Err(RcloneError::new(last, "rclone_failed"));
        }
        Ok(())
    }

    /// What is directly in path (clean, relative) of a remote: (name, is a folder), at most
    /// limit; true with them when there were more.
    pub async fn list(&self, remote: &Remote, path: &str, limit: usize) -> Result<(Vec<(String, bool)>, bool), RcloneError> {
        let target = format!("{}:{path}", remote.name);
        let (code, out, err) = self
            .run(
                &[
                    "lsjson",
                    "--max-depth=1",
                    "--no-mimetype",
                    "--no-modtime",
                    "--low-level-retries=1",
                    "--retries=1",
                    &target,
                ],
                None,
            )
            .await?;
        if code != 0 {
            let last = err.trim().lines().last().unwrap_or_default().to_string();
            return Err(RcloneError::new(last, "rclone_failed"));
        }
        let entries: Vec<serde_json::Value> =
            serde_json::from_str(&out).map_err(|_| RcloneError::new("too many entries to list", "browse_too_large"))?;
        let mut found: Vec<(String, bool)> = entries
            .iter()
            .filter_map(|e| Some((e.get("Name")?.as_str()?.to_string(), e.get("IsDir")?.as_bool()?)))
            .collect();
        let more = found.len() > limit;
        found.truncate(limit);
        Ok((found, more))
    }

    /// Sign in to Jottacloud with a personal login token: the options of the remote (TOKEN,
    /// tokenURL, client_id). The token goes to rclone on stdin; the setup's file is removed.
    pub async fn jottacloud_login(&self, login_token: &str) -> Result<BTreeMap<String, String>, RcloneError> {
        let login_token = login_token.trim();
        let valid = |c: char| c.is_ascii_alphanumeric() || "+/=_-".contains(c);
        if login_token.is_empty() || login_token.len() > LOGIN_TOKEN_LIMIT || !login_token.chars().all(valid) {
            return Err(RcloneError::new("not a login token", "login_token_invalid"));
        }
        let folder = self.conf.parent().map_or_else(|| PathBuf::from("/"), PathBuf::from);
        let file = folder.join(format!("login-{}.conf", crate::random::token(16)));
        let file_text = file.to_string_lossy().into_owned();
        let answer = format!("config_login_token={login_token}\0");
        let _ = tokio::fs::create_dir_all(&folder).await;
        let ran = self
            .run_with(
                &[
                    "config",
                    "create",
                    "quickrest-login",
                    JOTTACLOUD,
                    "config_type=standard",
                    "--non-interactive",
                    "--config",
                    &file_text,
                ],
                Some(answer.as_bytes()),
                &[("QR_ARGS_STDIN", "1")],
            )
            .await;
        let read = tokio::fs::read_to_string(&file).await.unwrap_or_default();
        let _ = tokio::fs::remove_file(&file).await;
        let (code, _, err) = ran?;
        let found: BTreeMap<String, String> = read
            .lines()
            .filter_map(|line| line.split_once('='))
            .map(|(key, value)| (key.trim().to_string(), value.trim().to_string()))
            .filter(|(key, value)| LOGIN_KEPT.contains(&key.as_str()) && !value.is_empty())
            .collect();
        if found.get(TOKEN).is_some_and(|t| t.starts_with('{')) {
            return Ok(found);
        }
        let last = err
            .trim()
            .lines()
            .last()
            .map_or_else(|| format!("rclone exited with code {code}"), str::to_string);
        Err(RcloneError::new(last, "login_failed"))
    }

    /// The version of rclone.
    pub async fn version(&self) -> Result<String, RcloneError> {
        let (code, out, _) = self.run(&["version"], None).await?;
        let mut words = out.split_whitespace();
        match (code, words.next(), words.next()) {
            (0, Some(_), Some(version)) => Ok(version.to_string()),
            _ => Err(RcloneError::new("rclone version failed", "rclone_missing")),
        }
    }
}

#[cfg(test)]
pub mod tests {
    //! Tests, and the helper other modules' tests use to run the fake rclone.
    use super::*;

    /// An Rclone running the fake, writing its file in folder.
    pub fn fake_rclone(folder: &std::path::Path) -> Rclone {
        let conf = folder.join("rclone/rclone.conf");
        let env: BTreeMap<String, String> = [
            ("PATH".to_string(), std::env::var("PATH").unwrap_or_default()),
            ("RCLONE_CONFIG".to_string(), conf.to_string_lossy().into_owned()),
        ]
        .into_iter()
        .collect();
        let binary = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fakes/rclone");
        Rclone::new(&binary.to_string_lossy(), env, conf, folder.join("known_hosts"))
    }

    /// A remote of a type.
    fn remote(id: &str, name: &str, kind: &str) -> Remote {
        Remote {
            id: id.into(),
            name: name.into(),
            kind: kind.into(),
            options: BTreeMap::new(),
            secret_names: Vec::new(),
        }
    }

    #[tokio::test]
    async fn writes_the_file_and_tests() {
        let dir = tempfile::tempdir().unwrap();
        let rclone = fake_rclone(dir.path());
        assert_eq!(rclone.version().await.unwrap(), "v1.68.2");
        let mut drive = remote("aaaa1111", "gdrive", "drive");
        drive.options.insert("scope".into(), "drive".into());
        let box_ = remote("cccc3333", "bad_box", "box");
        let sftp = remote("bbbb2222", "nas", "sftp");
        let mut secrets = BTreeMap::new();
        secrets.insert(
            "aaaa1111".to_string(),
            [("token".to_string(), "{\"a\":1}".to_string())].into_iter().collect(),
        );
        secrets.insert(
            "bbbb2222".to_string(),
            [("pass".to_string(), "hunter2".to_string())].into_iter().collect(),
        );
        let remotes = vec![drive.clone(), sftp, box_.clone()];
        rclone.write(&remotes, &secrets, &BTreeSet::new()).await.unwrap();
        let text = std::fs::read_to_string(&rclone.conf).unwrap();
        assert!(
            text.contains("[gdrive]\nscope = drive\ntoken = {\"a\":1}\ntype = drive\n"),
            "{text}"
        );
        assert!(text.contains("pass = obscured-2retnuh"), "{text}");
        assert!(text.contains("known_hosts_file = "), "{text}");
        // rclone refreshed the token: a write keeps it unless the page set a new one.
        std::fs::write(&rclone.conf, text.replace("{\"a\":1}", "{\"a\":2}")).unwrap();
        rclone.write(&remotes, &secrets, &BTreeSet::new()).await.unwrap();
        assert!(std::fs::read_to_string(&rclone.conf).unwrap().contains("{\"a\":2}"));
        rclone
            .write(&remotes, &secrets, &["aaaa1111".to_string()].into_iter().collect())
            .await
            .unwrap();
        assert!(std::fs::read_to_string(&rclone.conf).unwrap().contains("{\"a\":1}"));
        rclone.test(&drive).await.unwrap();
        let root = dir.path().join("remote");
        std::fs::create_dir_all(root.join("a/repo/keys")).unwrap();
        std::fs::write(root.join("a/repo/config"), "x").unwrap();
        std::fs::create_dir_all(root.join("a/other")).unwrap();
        let mut listing = fake_rclone(dir.path());
        listing
            .env
            .insert("FAKE_RCLONE_ROOT".into(), root.to_string_lossy().into_owned());
        let (entries, more) = listing.list(&drive, "a", 10).await.unwrap();
        assert_eq!(entries, vec![("other".to_string(), true), ("repo".to_string(), true)]);
        assert!(!more);
        let (entries, more) = listing.list(&drive, "a/repo", 1).await.unwrap();
        assert_eq!(entries.len(), 1);
        assert!(more);
        assert_eq!(listing.list(&box_, "", 10).await.unwrap_err().code, "rclone_failed");
        let err = rclone.test(&box_).await.unwrap_err();
        assert!(err.text.contains("access denied"), "{}", err.text);
        let absent = Rclone::new(
            "/nonexistent/rclone",
            BTreeMap::new(),
            dir.path().join("x"),
            dir.path().join("k"),
        );
        assert_eq!(absent.version().await.unwrap_err().code, "rclone_missing");
        assert_eq!(absent.obscure("x").await.unwrap_err().code, "rclone_missing");
    }

    #[tokio::test]
    async fn signs_in_to_jottacloud_with_a_login_token() {
        let dir = tempfile::tempdir().unwrap();
        let rclone = fake_rclone(dir.path());
        let found = rclone.jottacloud_login(" Zm9vYmFy== ").await.unwrap();
        assert_eq!(found["client_id"], "jottacli");
        assert_eq!(found["tokenURL"], "https://id.example/token");
        assert!(found[TOKEN].starts_with('{') && found[TOKEN].contains("Zm9vYmFy=="));
        assert!(!found.contains_key("configVersion") && !found.contains_key("type"));
        // The setup's own file is gone.
        let left: Vec<_> = std::fs::read_dir(dir.path().join("rclone")).unwrap().flatten().collect();
        assert!(left.is_empty(), "{left:?}");
        let refused = rclone.jottacloud_login("bad-token").await.unwrap_err();
        assert_eq!(refused.code, "login_failed");
        assert!(refused.text.contains("invalid_grant"));
        for wrong in ["", "has space", "x;rm", &"a".repeat(LOGIN_TOKEN_LIMIT + 1)] {
            assert_eq!(rclone.jottacloud_login(wrong).await.unwrap_err().code, "login_token_invalid");
        }
        // Every Jottacloud section says which sign-in made it.
        let mut remote = remote("aaaa2222", "jotta", JOTTACLOUD);
        remote.secret_names = vec![TOKEN.into()];
        let secrets = [(
            "aaaa2222".to_string(),
            [(TOKEN.to_string(), "{}".to_string())].into_iter().collect(),
        )]
        .into_iter()
        .collect();
        rclone.write(&[remote], &secrets, &BTreeSet::new()).await.unwrap();
        let text = std::fs::read_to_string(&rclone.conf).unwrap();
        assert!(text.contains("configVersion = 1\n"), "{text}");
    }
}
