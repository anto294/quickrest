//! `quickrest allow`: lets the service have one more folder of this machine.
//!
//! What QuickRest may read and write there is root's to say, in the environment of the service (BACKUP_ROOTS and
//! the others), out of reach of the page and of every request. So this is no request: it writes the file that root
//! would open in an editor, one line of it, and leaves the rest as it is. What the service has now is asked of it only
//! where the file does not say it, and it is started again only when that is asked for too.

use std::fmt::Write as _;
use std::io::ErrorKind;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Instant;

use serde_json::{Value, json};

use super::show::check_text;
use super::table::{Asked, Choice, JSON, OVER, RESTART, RESTORES, STORAGES};
use super::{Console, EXIT_OK, Halt, LOST_FOR, POLL, Service, Step};
use crate::alive;
use crate::config::{clean_path, parse_roots, within};
use crate::engine::RESTORE;
use crate::paths::open_to_others;
use crate::storage::write_atomic;

/// The file with the environment of the service, of the packages and of the install script.
const SETTINGS: &str = "/etc/quickrest/env";
/// systemd's program, and the unit.
const SYSTEMCTL: &str = "/usr/bin/systemctl";
const UNIT: &str = "quickrest.service";
/// Where a container has the folders of the machine that plans back up.
const BEHIND: &str = "/source";
/// What the unit has closed: these are read-only for the service (ProtectSystem=full).
const READ_ONLY: [&str; 4] = ["/boot", "/efi", "/etc", "/usr"];
/// And of these it has its own, where nothing of the machine's is (PrivateTmp, PrivateDevices).
const ITS_OWN: [&str; 3] = ["/dev", "/tmp", "/var/tmp"];

// ---------------------------
//   Place
// ---------------------------
/// Where the settings of the service are, and what starts it again.
pub struct Place {
    /// The file that systemd reads as it starts the service.
    pub settings: PathBuf,
    /// The program that starts it again.
    pub systemctl: PathBuf,
    /// How QuickRest was installed (updates::install_kind).
    pub kind: &'static str,
}

// ---------------------------
//   Place impl
// ---------------------------
impl Place {
    /// That of this machine, for this program.
    pub fn here() -> Self {
        let program = std::env::current_exe().unwrap_or_default();
        Self {
            settings: SETTINGS.into(),
            systemctl: SYSTEMCTL.into(),
            kind: crate::updates::install_kind(Path::new("/"), &program),
        }
    }
}

// ---------------------------
//   Kind
// ---------------------------
/// What a folder may be let be used for.
struct Kind {
    /// The option that asks for it; None for what is meant without one.
    choice: Option<&'static Choice>,
    /// The setting.
    variable: &'static str,
    /// The same among the roots that the service tells.
    roots: &'static str,
    /// What may be done in such a folder.
    may: &'static str,
    /// Whether QuickRest writes there, as root.
    writes: bool,
}

/// All of them.
const KINDS: [Kind; 4] = [
    Kind {
        choice: None,
        variable: "BACKUP_ROOTS",
        roots: "backup",
        may: "Plans may back up",
        writes: false,
    },
    Kind {
        choice: Some(&RESTORES),
        variable: "RESTORE_ROOTS",
        roots: "restore",
        may: "Restores may make a folder in",
        writes: true,
    },
    Kind {
        choice: Some(&OVER),
        variable: "RESTORE_INPLACE_ROOTS",
        roots: "inplace",
        may: "Restores may write over the files in",
        writes: true,
    },
    Kind {
        choice: Some(&STORAGES),
        variable: "REPO_ROOTS",
        roots: "repo",
        may: "Storages may be in",
        writes: true,
    },
];

// ---------------------------
//   Kind impl
// ---------------------------
impl Kind {
    /// What was asked for.
    fn of(asked: &Asked) -> Step<&'static Self> {
        let mut chosen = KINDS
            .iter()
            .filter(|kind| kind.choice.is_some_and(|choice| asked.has(choice)));
        match (chosen.next(), chosen.next()) {
            (Some(kind), None) => Ok(kind),
            (None, _) => Ok(&KINDS[0]),
            _ => Err(Halt::Usage("one of --restore, --in-place and --storage at a time".into())),
        }
    }

    /// The folders that the service has for it, from its configuration.
    fn has(&self, config: &Value) -> Vec<String> {
        let roots = config["roots"][self.roots].as_array();
        let texts = roots.into_iter().flatten().filter_map(Value::as_str);
        texts.map(str::to_string).collect()
    }
}

// ---------------------------
//   allow
// ---------------------------
/// Let the service have some folders; without one, say which it has.
pub async fn allow(asked: &Asked, service: &Service, console: &mut Console<'_>) -> Step<u8> {
    let (place, kind) = (&service.place, Kind::of(asked)?);
    let config = service.ask("GET", "/api/v1/config", None).await;
    if asked.words.is_empty() {
        let config = config?;
        if asked.has(&JSON) {
            console.say_json(&config["roots"]);
        } else {
            console.say(&listed(&config));
        }
        return Ok(EXIT_OK);
    }
    if place.kind == "docker" {
        let has = config.as_ref().map(|config| kind.has(config)).unwrap_or_default();
        let folders = asked.words.iter().map(|word| of_the_machine(kind, word));
        let folders: Vec<String> = folders.map(|word| by_its_path(kind, &word, place)).collect::<Step<_>>()?;
        return Err(Halt::Failed(in_a_container(kind, &folders, &has)));
    }
    if let Some(folder) = alive::silent(&asked.words, alive::BRIEF).await.first() {
        let why = "it does not answer: the server of the share that it is on is off, perhaps";
        return Err(Halt::Failed(format!("{folder}: {why}")));
    }
    let folders = wanted(kind, &asked.words, place)?;
    let settings = Settings::read(&place.settings, kind, &folders)?;
    // One that is set nowhere in the file may be set elsewhere, and this line would take its place.
    let has = config.as_ref().map(|config| kind.has(config)).unwrap_or_default();
    let now = settings.roots().unwrap_or_else(|| has.clone());
    let missing: Vec<String> = folders.iter().filter(|folder| !within(folder, &now)).cloned().collect();
    if !missing.is_empty() {
        let text = settings.with(&now, &missing)?;
        write_settings(&settings.path, &text).map_err(|err| not_written(&place.settings, &err))?;
    }
    let all = [now, missing.clone()].concat();
    let restarted = asked.has(&RESTART) && folders.iter().any(|folder| !within(folder, &has));
    if !asked.has(&JSON) {
        console.say(&told(kind, &folders, &missing, &all, place));
    }
    if restarted {
        start_again(service, kind, &folders, console).await?;
    }
    if asked.has(&JSON) {
        console.say_json(&json!({"variable": kind.variable, "folders": all, "restarted": restarted}));
    } else if restarted || folders.iter().all(|folder| within(folder, &has)) {
        console.say("QuickRest has it now.\n");
    } else {
        console.say("It holds once QuickRest is started again: sudo systemctl restart quickrest\n");
    }
    Ok(EXIT_OK)
}

// ---------------------------
//   listed
// ---------------------------
/// Which folders the service has, and for what.
fn listed(config: &Value) -> String {
    let width = KINDS.iter().map(|kind| kind.may.len()).max().unwrap_or(0);
    let mut text = String::new();
    for kind in &KINDS {
        let folders = kind.has(config);
        let folders = if folders.is_empty() {
            "nothing".into()
        } else {
            folders.join("  ")
        };
        let how = kind.choice.map(|choice| format!(" --{}", choice.name)).unwrap_or_default();
        let _ = writeln!(
            text,
            "{:width$}  {folders}\n{:width$}  ({}, quickrest allow{how} FOLDER)",
            kind.may, "", kind.variable
        );
    }
    text
}

// ---------------------------
//   of_the_machine
// ---------------------------
/// The path on the machine of a folder that is behind BEHIND in a container; any other as it is written. The page tells
/// the folders of a plan as they are there, and somebody may copy one.
fn of_the_machine(kind: &Kind, folder: &str) -> String {
    let its = folder
        .strip_prefix(BEHIND)
        .filter(|rest| rest.is_empty() || rest.starts_with('/'));
    match its.filter(|_| ["backup", "inplace"].contains(&kind.roots)) {
        Some("") => "/".into(),
        its => its.unwrap_or(folder).into(),
    }
}

// ---------------------------
//   in_a_container
// ---------------------------
/// What to do where QuickRest runs in a container: it has of the machine what it is given. folders are as they are
/// called on the machine, has is what the setting has in the container now.
///
/// To write over the files of a plan it needs them where the plan has them, and not read-only.
fn in_a_container(kind: &Kind, folders: &[String], has: &[String]) -> String {
    let (reads, over) = (kind.roots == "backup", kind.roots == "inplace");
    let named = |folder: &String| {
        let last = folder.rsplit('/').next().unwrap_or_default();
        match kind.roots {
            "repo" => format!("/repositories/{last}"),
            "restore" => format!("/restore/{last}"),
            _ => format!("{BEHIND}{}", folder.trim_end_matches('/')),
        }
    };
    let only = if reads { ":ro" } else { "" };
    let line = |folder: &String| format!("  - {folder}:{}{only}\n", named(folder));
    let lines = folders.iter().map(line).collect::<Vec<_>>().concat();
    let there = if over {
        let mut all = has.to_vec();
        all.extend(folders.iter().map(named).filter(|folder| !within(folder, has)));
        format!("this under its environment:\n  {}: {}\n", kind.variable, all.join(":"))
    } else {
        String::new()
    };
    let so = if over { ", without \":ro\"" } else { "" };
    format!(
        "QuickRest runs in a container, which has of the machine the folders that it is given. Add this under the volumes of \
         its compose.yaml{so}:\n{lines}{there}and make the container again (docker compose up -d)."
    )
}

// ---------------------------
//   by_its_path
// ---------------------------
/// The folder that a word names, when its path alone does not say that the service cannot have it.
fn by_its_path(kind: &Kind, word: &str, place: &Place) -> Step<String> {
    let refused = |why: &str| Err(Halt::Failed(format!("{word}: {why}")));
    let Some(folder) = clean_path(word) else {
        return refused("write its whole path, from / on, without \"..\"");
    };
    // The unit's own: one that starts QuickRest otherwise has it closed as it likes.
    let of_a_unit = !["other", "docker"].contains(&place.kind);
    if of_a_unit && within(&folder, &ITS_OWN) {
        return refused("the service has a /tmp and a /dev of its own, and never sees those of the machine");
    }
    if of_a_unit && kind.writes && within(&folder, &READ_ONLY) {
        return refused("systemd keeps /etc, /usr and /boot read-only for the service: it cannot write there");
    }
    if kind.writes && folder == "/" {
        return refused("QuickRest writes there as root, and all of the machine is too much: name the folders");
    }
    if parse_roots(Some(&folder)) != [folder.clone()] {
        return refused("a space or \":\" in the name would be read as the end of it: allow the folder it is in");
    }
    Ok(folder)
}

// ---------------------------
//   wanted
// ---------------------------
/// The folders asked for, each one that the service can have.
fn wanted(kind: &Kind, words: &[String], place: &Place) -> Step<Vec<String>> {
    let mut folders = Vec::new();
    for word in words {
        let refused = |why: &str| Err(Halt::Failed(format!("{word}: {why}")));
        let folder = by_its_path(kind, word, place)?;
        match std::fs::metadata(&folder) {
            Ok(found) if found.is_dir() => {}
            Ok(_) => return refused("it is a file: allow the folder it is in"),
            Err(_) => return refused("there is no such folder on this machine"),
        }
        if !folders.contains(&folder) {
            folders.push(folder);
        }
    }
    Ok(folders)
}

// ---------------------------
//   Settings
// ---------------------------
/// The file with the settings, and where the one asked for is in it.
struct Settings {
    /// The file itself, when the one named is a link to it.
    path: PathBuf,
    /// The setting.
    variable: &'static str,
    /// Its lines, each with its end.
    lines: Vec<String>,
    /// The line that sets it: the last one counts.
    at: Option<usize>,
}

// ---------------------------
//   Settings impl
// ---------------------------
impl Settings {
    /// Read the file at path for a kind; folders are for who has to do without it.
    fn read(path: &Path, kind: &Kind, folders: &[String]) -> Step<Self> {
        let real = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let text = std::fs::read_to_string(&real).map_err(|err| match err.kind() {
            ErrorKind::PermissionDenied => Halt::Failed("only root may do this: sudo quickrest allow ...".into()),
            ErrorKind::NotFound => Halt::Failed(format!(
                "there is no {} here: add {} to {} where QuickRest is given its environment, and start it again",
                path.display(),
                folders.join(":"),
                kind.variable
            )),
            _ => Halt::Failed(format!("{} cannot be read: {err}", path.display())),
        })?;
        let lines: Vec<String> = text.split_inclusive('\n').map(str::to_string).collect();
        let at = lines.iter().rposition(|line| name_in(line) == Some(kind.variable));
        Ok(Self {
            path: real,
            variable: kind.variable,
            lines,
            at,
        })
    }

    /// What the file sets it to; None when it does not.
    fn roots(&self) -> Option<Vec<String>> {
        let (_, value) = self.lines[self.at?].split_once('=')?;
        let value = value.trim();
        let bare = ['"', '\'']
            .iter()
            .find_map(|quote| value.strip_prefix(*quote)?.strip_suffix(*quote));
        Some(parse_roots(Some(bare.unwrap_or(value))))
    }

    /// The file with some folders more; now are those there are, for a line of its own when there is none.
    fn with(&self, now: &[String], more: &[String]) -> Step<String> {
        let mut lines = self.lines.clone();
        if let Some(at) = self.at {
            lines[at] = longer(&lines[at], more).ok_or_else(|| {
                let line = lines[at].trim_end();
                Halt::Failed(format!(
                    "{} has a line that is better changed by hand, for its quotes or since it goes on over the next one: add {} \
                     to it\n  {line}",
                    self.path.display(),
                    more.join(":")
                ))
            })?;
        } else {
            let line = format!("{}={}\n", self.variable, [now, more].concat().join(":"));
            // Under the line that shows how it is written, when there is one.
            let shown = |line: &String| line.trim_start_matches(['#', ' ']).split('=').next() == Some(self.variable);
            let after = lines
                .iter()
                .rposition(|line| line.starts_with('#') && line.contains('=') && shown(line));
            let at = after.map_or(lines.len(), |after| after + 1);
            if let Some(before) = at.checked_sub(1).and_then(|before| lines.get_mut(before))
                && !before.ends_with('\n')
            {
                before.push('\n');
            }
            lines.insert(at, line);
        }
        Ok(lines.concat())
    }
}

/// The setting that a line of the file sets, None for a comment and for anything else.
fn name_in(line: &str) -> Option<&str> {
    let line = line.trim_start();
    if line.starts_with(['#', ';']) {
        return None;
    }
    line.split_once('=').map(|(name, _)| name.trim())
}

/// A line that sets some folders, with more of them; None for one that is not as simple as it looks.
fn longer(line: &str, more: &[String]) -> Option<String> {
    let (name, rest) = line.split_once('=')?;
    let (value, end) = rest.split_at(rest.trim_end().len());
    let (space, value) = value.split_at(value.len() - value.trim_start().len());
    let quote = value.chars().next().filter(|first| ['"', '\''].contains(first));
    let inside = match quote {
        Some(quote) => value.get(1..)?.strip_suffix(quote)?,
        None => value,
    };
    if inside.contains(['"', '\'', '\\']) {
        return None;
    }
    let before = inside.trim_end_matches([':', ' ']);
    let between = if before.is_empty() { "" } else { ":" };
    let quote = quote.map(String::from).unwrap_or_default();
    Some(format!(
        "{name}={space}{quote}{before}{between}{}{quote}{end}",
        more.join(":")
    ))
}

/// Write the file in one step, for who could read it before and for nobody else.
fn write_settings(path: &Path, text: &str) -> std::io::Result<()> {
    let was = std::fs::metadata(path)?;
    write_atomic(path, text.as_bytes())?;
    std::os::unix::fs::chown(path, Some(was.uid()), Some(was.gid()))?;
    std::fs::set_permissions(path, was.permissions())
}

/// Why it was not written.
fn not_written(path: &Path, err: &std::io::Error) -> Halt {
    Halt::Failed(match err.kind() {
        ErrorKind::PermissionDenied => "only root may do this: sudo quickrest allow ...".into(),
        _ => format!("{} cannot be written: {err}", path.display()),
    })
}

// ---------------------------
//   told
// ---------------------------
/// What was done, and what to look at.
fn told(kind: &Kind, folders: &[String], missing: &[String], all: &[String], place: &Place) -> String {
    let mut text = String::new();
    for folder in folders.iter().filter(|folder| !missing.contains(folder)) {
        let _ = writeln!(text, "{folder} is allowed already.");
    }
    if !missing.is_empty() {
        let _ = writeln!(text, "{} {}.", kind.may, missing.join(", "));
        let _ = writeln!(
            text,
            "  {}={}\n  in {}",
            kind.variable,
            all.join(":"),
            place.settings.display()
        );
    }
    // Whoever can change a folder where root writes has root write elsewhere.
    for folder in missing.iter().filter(|_| kind.writes) {
        if let Some((path, who)) = open_to_others(Path::new(folder)) {
            let params = json!({"name": kind.variable, "path": path, "who": who});
            let _ = writeln!(text, "Note: {}", check_text(&json!({"code": "roots_open", "params": params})));
        }
    }
    text
}

// ---------------------------
//   start_again
// ---------------------------
/// Have systemd start the service again, and wait for it to have the folders. Not in the middle of a restore: a backup
/// goes on after it from where it was, and that does not.
async fn start_again(service: &Service, kind: &Kind, folders: &[String], console: &mut Console<'_>) -> Step<()> {
    if let Ok(status) = service.ask("GET", "/api/v1/status", None).await {
        let mut running = status["operations"].as_array().into_iter().flatten();
        if let Some(restore) = running.find(|op| op["kind"] == RESTORE) {
            return Err(Halt::Failed(format!(
                "QuickRest was not started again: a restore is under way (quickrest log {}), and would not go on after it. Once it \
                 is over: sudo systemctl restart quickrest",
                restore["id"]
            )));
        }
    }
    console.progress("Starting QuickRest again...");
    let mut command = tokio::process::Command::new(&service.place.systemctl);
    command.args(["restart", UNIT]).stdin(Stdio::null());
    let failed = |why: &str| Halt::Failed(format!("QuickRest was not started again: {why}"));
    let ran = command.output().await.map_err(|err| failed(&err.to_string()))?;
    if !ran.status.success() {
        return Err(failed(String::from_utf8_lossy(&ran.stderr).trim()));
    }
    let begun = Instant::now();
    loop {
        if let Ok(config) = service.ask("GET", "/api/v1/config", None).await {
            let has = kind.has(&config);
            if folders.iter().all(|folder| within(folder, &has)) {
                return Ok(());
            }
            return Err(Halt::Failed(format!(
                "QuickRest was started again, and does not have it: something else sets {} for it (systemctl cat quickrest)",
                kind.variable
            )));
        }
        if begun.elapsed() > LOST_FOR {
            return Err(Halt::Failed(
                "QuickRest was started again, and does not answer: journalctl -u quickrest says why".into(),
            ));
        }
        tokio::time::sleep(POLL).await;
    }
}

#[cfg(test)]
mod tests {
    use super::super::{EXIT_FAILED, EXIT_USAGE, run};
    use super::*;
    use axum::Json;
    use axum::routing::get;
    use std::os::unix::fs::PermissionsExt as _;
    use std::sync::{Arc, Mutex};
    use tokio_util::sync::CancellationToken;

    /// A service made up for a test, that has the folders of the file as it was when it was last started.
    struct Machine {
        /// Its files: the settings (env), what the service read of them (read), and some folders.
        dir: tempfile::TempDir,
        /// The service.
        service: Service,
        /// What it says that runs.
        operations: Arc<Mutex<Value>>,
    }

    impl Machine {
        /// With these settings, installed so.
        fn new(settings: &str, kind: &'static str) -> Self {
            let dir = tempfile::tempdir().unwrap();
            for folder in ["photos", "films", "with space", "srv/inside"] {
                std::fs::create_dir_all(dir.path().join(folder)).unwrap();
            }
            for name in ["env", "read"] {
                std::fs::write(dir.path().join(name), settings).unwrap();
            }
            std::fs::set_permissions(dir.path().join("env"), std::fs::Permissions::from_mode(0o640)).unwrap();
            let (env, read) = (dir.path().join("env"), dir.path().join("read"));
            let script = format!(
                "#!/bin/sh\necho \"$*\" >> {0}/asked\ncp {0}/env {0}/read\n",
                dir.path().display()
            );
            crate::procs::tests::program(&dir.path().join("systemctl"), &script);
            let operations: Arc<Mutex<Value>> = Arc::new(Mutex::new(json!([])));
            let running = Arc::clone(&operations);
            let config = move || async move {
                let text = std::fs::read_to_string(read).unwrap_or_default();
                let set = |name: &str| {
                    let line = text.lines().rfind(|line| name_in(line) == Some(name));
                    parse_roots(line.and_then(|line| line.split_once('=')).map(|(_, value)| value))
                };
                Json(
                    json!({"roots": {"backup": set("BACKUP_ROOTS"), "restore": set("RESTORE_ROOTS"),
                    "inplace": set("RESTORE_INPLACE_ROOTS"), "repo": set("REPO_ROOTS")}}),
                )
            };
            let status = move || async move { Json(json!({"operations": *running.lock().unwrap()})) };
            let router = axum::Router::new()
                .route("/api/v1/config", get(config))
                .route("/api/v1/status", get(status));
            let socket = dir.path().join("made-up.sock");
            let listener = tokio::net::UnixListener::bind(&socket).unwrap();
            tokio::spawn(async move { axum::serve(listener, router).await });
            let service = Service {
                socket,
                gateway: "/nonexistent/web/cli.sock".into(),
                who: "root".into(),
                place: Place {
                    settings: env,
                    systemctl: dir.path().join("systemctl"),
                    kind,
                },
            };
            Self {
                dir,
                service,
                operations,
            }
        }

        /// The path of something in it.
        fn at(&self, name: &str) -> String {
            self.dir.path().join(name).to_string_lossy().into_owned()
        }

        /// Its settings now.
        fn settings(&self) -> String {
            std::fs::read_to_string(self.at("env")).unwrap()
        }

        /// What systemd was asked.
        fn asked(&self) -> String {
            std::fs::read_to_string(self.at("asked")).unwrap_or_default()
        }

        /// quickrest allow with some words: its exit code, what it printed and its errors.
        async fn allow(&self, words: &[&str]) -> (u8, String, String) {
            let words: Vec<String> = std::iter::once(&"allow").chain(words).map(ToString::to_string).collect();
            let (mut out, mut err) = (Vec::new(), Vec::new());
            let mut console = Console::new(&mut out, &mut err, false);
            let code = run(&words, &self.service, &mut console, &CancellationToken::new()).await;
            (code, String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap())
        }
    }

    /// A folder more is a line longer: the rest of the file, who may read it and its comments stay as they were.
    #[tokio::test]
    async fn a_folder_more_in_the_line_of_the_file() {
        let before = "# Folders\nBACKUP_ROOTS=/etc:/home\nRESTORE_ROOTS=/srv/restore\n\n#RESTORE_INPLACE_ROOTS=/srv/documents:/home\n\n\
                      WEBUI_PASSWORD=\"BACKUP_ROOTS=x y\"\n";
        let machine = Machine::new(before, "other");
        let (photos, films) = (machine.at("photos"), machine.at("films"));
        let (code, out, err) = machine.allow(&[&photos]).await;
        assert_eq!((code, err.as_str()), (EXIT_OK, ""));
        let line = format!("BACKUP_ROOTS=/etc:/home:{photos}");
        assert_eq!(
            out,
            format!(
                "Plans may back up {photos}.\n  {line}\n  in {}\nIt holds once QuickRest is started again: sudo systemctl restart \
                 quickrest\n",
                machine.at("env")
            )
        );
        assert_eq!(
            machine.settings(),
            before.replace("BACKUP_ROOTS=/etc:/home\n", &format!("{line}\n"))
        );
        assert_eq!(
            std::fs::metadata(machine.at("env")).unwrap().permissions().mode() & 0o777,
            0o640
        );
        assert_eq!(machine.asked(), "");
        // Once more nothing is written: it waits for the service still, that has it once it is started again.
        let (code, out, _) = machine.allow(&[&photos, "/etc/apt"]).await;
        assert_eq!(code, EXIT_OK);
        assert!(
            out.contains(&format!("{photos} is allowed already.\n/etc/apt is allowed already.\n")),
            "{out}"
        );
        assert!(out.ends_with("sudo systemctl restart quickrest\n"), "{out}");
        assert_eq!(machine.settings().matches(&photos).count(), 1);
        // One that no line sets goes under the one that shows how it is written.
        let (code, out, _) = machine.allow(&["--in-place", &films]).await;
        assert_eq!(code, EXIT_OK, "{out}");
        let shown = format!("#RESTORE_INPLACE_ROOTS=/srv/documents:/home\nRESTORE_INPLACE_ROOTS={films}\n\n");
        assert!(machine.settings().contains(&shown), "{}", machine.settings());
        // And at the end, when there is none.
        let (code, out, _) = machine.allow(&["--storage", &photos, &films, "--json"]).await;
        let told: Value = serde_json::from_str(&out).unwrap();
        assert_eq!((code, &told["restarted"]), (EXIT_OK, &json!(false)));
        assert_eq!(
            (&told["variable"], &told["folders"]),
            (&json!("REPO_ROOTS"), &json!([photos, films]))
        );
        assert!(machine.settings().ends_with(&format!("x y\"\nREPO_ROOTS={photos}:{films}\n")));
    }

    /// A setting that comes from elsewhere, as from a file of root's beside the unit, keeps its folders in the line that
    /// takes its place.
    #[tokio::test]
    async fn what_is_set_elsewhere_is_not_lost() {
        let machine = Machine::new("REPO_ROOTS=/srv/r\n", "other");
        std::fs::write(machine.at("read"), "BACKUP_ROOTS=/etc:/home\n").unwrap();
        let photos = machine.at("photos");
        let (code, out, _) = machine.allow(&[&photos]).await;
        assert_eq!(code, EXIT_OK, "{out}");
        let line = format!("BACKUP_ROOTS=/etc:/home:{photos}\n");
        assert_eq!(machine.settings(), format!("REPO_ROOTS=/srv/r\n{line}"));
        // Of two lines that set the same the last one counts, for systemd too.
        let machine = Machine::new("BACKUP_ROOTS=/etc\nBACKUP_ROOTS=/home\n", "other");
        let photos = machine.at("photos");
        assert_eq!(machine.allow(&[&photos]).await.0, EXIT_OK);
        assert_eq!(
            machine.settings(),
            format!("BACKUP_ROOTS=/etc\nBACKUP_ROOTS=/home:{photos}\n")
        );
    }

    /// With --restart it is started again, and has the folder by the time it is said; not in the middle of a restore.
    #[tokio::test]
    async fn is_started_again_when_asked() {
        let machine = Machine::new("BACKUP_ROOTS=/etc", "other");
        let photos = machine.at("photos");
        *machine.operations.lock().unwrap() = json!([{"id": 7, "kind": "backup"}, {"id": 12, "kind": "restore"}]);
        let (code, _, err) = machine.allow(&["--restart", &photos]).await;
        assert_eq!((code, machine.asked().as_str()), (EXIT_FAILED, ""));
        assert!(err.contains("a restore is under way (quickrest log 12)"), "{err}");
        // It is written all the same, and the next time only the start is left to do.
        assert_eq!(machine.settings(), format!("BACKUP_ROOTS=/etc:{photos}"));
        *machine.operations.lock().unwrap() = json!([{"id": 7, "kind": "backup"}]);
        let (code, out, err) = machine.allow(&["--restart", &photos]).await;
        assert_eq!((code, err.as_str()), (EXIT_OK, ""), "{out}");
        assert_eq!(
            (machine.asked().as_str(), out.lines().last()),
            ("restart quickrest.service\n", Some("QuickRest has it now."))
        );
        // It has it: nothing to do, and nothing is started again.
        let (code, out, _) = machine.allow(&["--restart", &photos]).await;
        assert_eq!((code, machine.asked().lines().count()), (EXIT_OK, 1));
        assert_eq!(out, format!("{photos} is allowed already.\nQuickRest has it now.\n"));
        // What systemd says when it does not, and a setting that comes from elsewhere.
        let fails = "#!/bin/sh\necho 'Unit quickrest.service not found.' >&2\nexit 5\n";
        for (script, words) in [
            (fails, "Unit quickrest.service not found."),
            ("#!/bin/sh\n", "something else sets BACKUP_ROOTS"),
        ] {
            crate::procs::tests::program(Path::new(&machine.at("systemctl")), script);
            let (code, _, err) = machine.allow(&["--restart", &machine.at("films")]).await;
            assert_eq!(code, EXIT_FAILED);
            assert!(err.contains(words), "{err}");
        }
    }

    /// Without a folder it says which there are; with a service that does not run, that it does not.
    #[tokio::test]
    async fn says_which_there_are() {
        let machine = Machine::new("BACKUP_ROOTS=/etc /home\nREPO_ROOTS=/srv/r\n", "other");
        let (code, out, _) = machine.allow(&[]).await;
        assert_eq!(code, EXIT_OK);
        let rows: Vec<Vec<&str>> = out
            .lines()
            .map(|line| line.split("  ").map(str::trim).filter(|part| !part.is_empty()).collect())
            .collect();
        assert_eq!(rows[0], ["Plans may back up", "/etc", "/home"]);
        assert_eq!(rows[1], ["(BACKUP_ROOTS, quickrest allow FOLDER)"]);
        assert_eq!(rows[2], ["Restores may make a folder in", "nothing"]);
        assert_eq!(rows[5], ["(RESTORE_INPLACE_ROOTS, quickrest allow --in-place FOLDER)"]);
        assert_eq!(rows[6], ["Storages may be in", "/srv/r"]);
        let (_, out, _) = machine.allow(&["--json"]).await;
        assert_eq!(
            serde_json::from_str::<Value>(&out).unwrap()["backup"],
            json!(["/etc", "/home"])
        );
        std::fs::remove_file(&machine.service.socket).unwrap();
        let (code, _, err) = machine.allow(&[]).await;
        assert!(code == EXIT_FAILED && err.contains("the service does not run here"), "{err}");
        // The file is written all the same.
        let (code, out, _) = machine.allow(&[&machine.at("photos")]).await;
        assert_eq!(code, EXIT_OK, "{out}");
        assert!(machine.settings().starts_with("BACKUP_ROOTS=/etc /home:"));
    }

    /// What cannot be a folder of QuickRest's is refused, and nothing is written.
    #[tokio::test]
    async fn what_cannot_be_allowed_is_refused() {
        let before = "BACKUP_ROOTS=/srv\n";
        let machine = Machine::new(before, "other");
        std::fs::write(machine.at("a-file"), "x").unwrap();
        for (words, why) in [
            (vec!["photos".to_string()], "write its whole path"),
            (vec![machine.at("photos/../films")], "write its whole path"),
            (vec![machine.at("gone")], "there is no such folder"),
            (vec![machine.at("a-file")], "it is a file"),
            (vec![machine.at("with space")], "a space"),
            (vec!["--storage".into(), "/".into()], "name the folders"),
            // One that is right does not make up for one that is not.
            (vec![machine.at("photos"), machine.at("gone")], "there is no such folder"),
        ] {
            let words: Vec<&str> = words.iter().map(String::as_str).collect();
            let (code, _, err) = machine.allow(&words).await;
            assert!(code == EXIT_FAILED && err.contains(why), "{words:?}: {err}");
        }
        let (code, _, err) = machine.allow(&["--storage", "--restore", "/srv"]).await;
        assert!(code == EXIT_USAGE && err.contains("at a time"), "{err}");
        assert_eq!(machine.settings(), before);
        // The unit has some closed, for what is written alone or for everything.
        let packaged = Machine::new(before, "apt");
        for (words, why) in [
            (vec![packaged.at("photos")], "a /tmp and a /dev of its own"),
            (vec!["--in-place".into(), "/etc".into()], "read-only for the service"),
            (vec!["--storage".into(), "/usr/local".into()], "read-only for the service"),
        ] {
            let words: Vec<&str> = words.iter().map(String::as_str).collect();
            let (code, _, err) = packaged.allow(&words).await;
            assert!(code == EXIT_FAILED && err.contains(why), "{words:?}: {err}");
        }
        assert_eq!(packaged.allow(&["/etc"]).await.0, EXIT_OK);
        // In a container it is the file of docker compose, and somebody else's to change.
        let contained = Machine::new(before, "docker");
        let (code, _, err) = contained.allow(&["/srv/photos"]).await;
        assert!(
            code == EXIT_FAILED && err.contains("  - /srv/photos:/source/srv/photos:ro\n"),
            "{err}"
        );
        for (option, folder, line) in [
            ("--storage", "/mnt/disk", "  - /mnt/disk:/repositories/disk\n"),
            ("--restore", "/mnt/disk", "  - /mnt/disk:/restore/disk\n"),
            // Only what plans back up is behind that one.
            ("--storage", "/source/disk", "  - /source/disk:/repositories/disk\n"),
        ] {
            let (_, _, err) = contained.allow(&[option, folder]).await;
            assert!(
                err.contains(line) && err.ends_with("again (docker compose up -d).\n"),
                "{err}"
            );
        }
        // A restore finds the files where the plan has them, whichever of the two paths somebody wrote.
        let (_, _, err) = contained
            .allow(&["--in-place", "/srv/app", "/source/srv/db", "/sources"])
            .await;
        let asked = "compose.yaml, without \":ro\":\n  - /srv/app:/source/srv/app\n  - /srv/db:/source/srv/db\n  \
                     - /sources:/source/sources\nthis under its environment:\n  \
                     RESTORE_INPLACE_ROOTS: /source/srv/app:/source/srv/db:/source/sources\nand make";
        assert!(err.contains(asked), "{err}");
        let some = Machine::new("RESTORE_INPLACE_ROOTS=/source/home:/source/srv\n", "docker");
        let (_, _, err) = some.allow(&["--in-place", "/srv/app", "/opt"]).await;
        assert!(
            err.contains("\n  RESTORE_INPLACE_ROOTS: /source/home:/source/srv:/source/opt\n"),
            "{err}"
        );
        // The whole machine may be read, by either name, and never written over; what is no path is no folder.
        for whole in ["/", "/source", "/source/"] {
            let (_, _, err) = contained.allow(&[whole]).await;
            assert!(err.contains(":\n  - /:/source:ro\nand make"), "{whole}: {err}");
            let (_, _, err) = contained.allow(&["--in-place", whole]).await;
            assert!(err.contains("/: QuickRest writes there as root"), "{whole}: {err}");
        }
        // What systemd has closed for the service is none of a container's.
        let (_, _, err) = contained.allow(&["--in-place", "/etc/nginx"]).await;
        assert!(err.contains("  - /etc/nginx:/source/etc/nginx\n"), "{err}");
        for (option, wrong, why) in [
            ("--in-place", "srv/app", "write its whole path"),
            ("--storage", "/mnt/../disk", "write its whole path"),
            ("--restore", "/mnt/a:b", "a space or \":\""),
        ] {
            let (code, _, err) = contained.allow(&[option, wrong]).await;
            assert!(code == EXIT_FAILED && err.contains(&format!("{wrong}: {why}")), "{err}");
        }
        assert_eq!(contained.settings(), before);
        // Without the file there is nothing to write.
        std::fs::remove_file(machine.at("env")).unwrap();
        let (code, _, err) = machine.allow(&[&machine.at("photos")]).await;
        assert!(
            code == EXIT_FAILED && err.contains("to BACKUP_ROOTS where QuickRest is given its environment"),
            "{err}"
        );
    }

    /// A line as somebody may write one, with a folder more; None for one that is left to a person.
    #[test]
    fn a_line_with_one_more() {
        let more = ["/new".to_string()];
        for (line, longer_) in [
            ("BACKUP_ROOTS=/a:/b\n", Some("BACKUP_ROOTS=/a:/b:/new\n")),
            ("BACKUP_ROOTS=/a", Some("BACKUP_ROOTS=/a:/new")),
            ("BACKUP_ROOTS=\n", Some("BACKUP_ROOTS=/new\n")),
            ("BACKUP_ROOTS=\"/a /b\" \n", Some("BACKUP_ROOTS=\"/a /b:/new\" \n")),
            ("BACKUP_ROOTS='/a:'\n", Some("BACKUP_ROOTS='/a:/new'\n")),
            ("  BACKUP_ROOTS = /a\n", Some("  BACKUP_ROOTS = /a:/new\n")),
            ("BACKUP_ROOTS=\"\"\n", Some("BACKUP_ROOTS=\"/new\"\n")),
            ("BACKUP_ROOTS=/a:\\\n", None),
            ("BACKUP_ROOTS=\"/a\":/b\n", None),
            ("BACKUP_ROOTS=\"/a\n", None),
        ] {
            assert_eq!(longer(line, &more).as_deref(), longer_, "{line:?}");
        }
        assert_eq!(name_in("BACKUP_ROOTS=/a"), Some("BACKUP_ROOTS"));
        for line in ["#BACKUP_ROOTS=/a", " ; BACKUP_ROOTS=/a", "BACKUP_ROOTS", ""] {
            assert_eq!(name_in(line), None, "{line}");
        }
    }

    /// Where somebody else can change a folder that root is to write in, that is said.
    #[tokio::test]
    async fn an_open_folder_is_told() {
        let machine = Machine::new("REPO_ROOTS=/srv\n", "other");
        let films = machine.at("films");
        std::fs::set_permissions(&films, std::fs::Permissions::from_mode(0o777)).unwrap();
        let (code, out, _) = machine.allow(&["--storage", &films]).await;
        assert!(
            code == EXIT_OK && out.contains("Note: ") && out.contains("REPO_ROOTS"),
            "{out}"
        );
        assert!(!machine.allow(&[&films]).await.1.contains("Note: "), "it is only read");
    }
}
