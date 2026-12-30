//! The containers of this machine, as Docker and Podman tell them (daemon.rs): the folders and
//! the volumes each keeps its data in, which a plan can back up, and the databases that run in
//! them, which a plan dumps. The plan editor lists them to choose from.
//!
//! What a plan backs up are folders, written in it: what a daemon answers is proposed to a person
//! and never widens a backup by itself. The plan remembers the containers it was made for
//! (Plan::containers), and each of its backups looks whether they keep something that no plan
//! backs up: a volume added since, a container that is gone (uncovered).
//!
//! A plan may have them stand still while their files are read, stopped or paused: those that may
//! write to what it backs up (writers), and nobody else. still.rs does it.

pub mod daemon;
pub mod still;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use futures_util::StreamExt as _;
use hyper::Method;
use regex::Regex;
use serde::Serialize;
use serde_json::{Value, json};

use self::daemon::Silence;
use self::still::Now;
use crate::config::{Config, Plan, clean_path, within};
use crate::consts::{Env, env_flag, env_text};
use crate::disks::Watch;
use crate::paths::{real_within, realpath};
use crate::store::Store;
use crate::text::{clip, printable};

/// The programs that run containers, as a plan names them.
pub const RUNTIMES: [&str; 2] = ["docker", "podman"];
/// Where each listens, unless its variable says otherwise.
const SOCKETS: [(&str, &str, &str); 2] = [
    ("docker", "DOCKER_SOCKET", "/var/run/docker.sock"),
    ("podman", "PODMAN_SOCKET", "/run/podman/podman.sock"),
];
/// The value of such a variable that asks nobody.
const NOBODY: &str = "none";
/// How long a look at all of them may take: each is asked for its list and for its databases, and
/// a folder may be on a disk that does not answer.
const LOOK_TIME: Duration = Duration::from_secs(if cfg!(test) { 5 } else { 25 });
/// How many containers a daemon is asked about at the same time: one it cannot tell of, that is
/// waited for until nobody waits any more (daemon::ask), holds up none of the others.
const AT_ONCE: usize = 32;
/// The containers read of a daemon at most, and the folders of each.
const MAX_CONTAINERS: usize = 1000;
const MAX_FOLDERS: usize = 100;
/// The letters of an image's name shown at most.
const IMAGE_SHOWN: usize = 120;
/// The links followed from one folder of the machine to another, at most.
const LINKS: usize = 8;
/// The letters of an ID that Docker and Podman show.
const SHORT_ID: usize = 12;

/// The name of a container or of a project, as Docker and Podman let one be; and what a plan
/// writes for it (config.rs checks it): docker:NAME, or docker:PROJECT/* for all those of one.
pub const NAME: &str = "[A-Za-z0-9][A-Za-z0-9_.-]{0,127}";
static NAMED: LazyLock<Regex> = LazyLock::new(|| Regex::new(&format!("^{NAME}$")).expect("valid"));
/// The ID of a container.
static ID: LazyLock<Regex> = LazyLock::new(|| Regex::new("^[0-9a-f]{12,64}$").expect("valid"));
/// The container that Podman makes to hold the others of a pod together: nobody's, and empty.
static OF_A_POD: LazyLock<Regex> = LazyLock::new(|| Regex::new("^[0-9a-f]{12}-infra$").expect("valid"));

/// Folders of the machine itself, which a program that looks after it is given: whole, or a file.
const OF_THE_MACHINE: [&str; 33] = [
    "/",
    "/bin",
    "/etc",
    "/etc/ca-certificates",
    "/etc/docker",
    "/etc/group",
    "/etc/hostname",
    "/etc/hosts",
    "/etc/localtime",
    "/etc/machine-id",
    "/etc/os-release",
    "/etc/passwd",
    "/etc/resolv.conf",
    "/etc/shadow",
    "/etc/ssl/certs",
    "/etc/systemd",
    "/etc/timezone",
    "/lib",
    "/lib64",
    "/sbin",
    "/tmp",
    "/usr",
    "/usr/bin",
    "/usr/lib",
    "/usr/share/ca-certificates",
    "/usr/share/zoneinfo",
    "/var",
    "/var/lib",
    "/var/lib/containers",
    "/var/lib/containers/storage/volumes",
    "/var/lib/docker",
    "/var/lib/docker/volumes",
    "/var/lib/systemd",
];
/// The same, with all that is in them.
const TREES_OF_THE_MACHINE: [&str; 10] = [
    "/boot",
    "/dev",
    "/lib/modules",
    "/proc",
    "/run",
    "/sys",
    "/usr/lib/modules",
    "/var/lib/docker/containers",
    "/var/log",
    "/var/run",
];

/// The databases whose dump a plan makes, by a word of the image's name.
const IMAGES: [(&str, &str); 7] = [
    ("postgres", "postgresql"),
    ("postgis", "postgresql"),
    ("pgvector", "postgresql"),
    ("pgvecto", "postgresql"),
    ("timescaledb", "postgresql"),
    ("mariadb", "mariadb"),
    ("mysql", "mysql"),
];
/// Words of the images that work with a database and are none.
const NOT_DATABASES: [&str; 13] = [
    "admin",
    "backup",
    "bouncer",
    "client",
    "exporter",
    "meta",
    "operator",
    "pool",
    "proxy",
    "rest",
    "router",
    "tuner",
    "workbench",
];
/// Where the images of databases keep them, inside the container.
const DATA: [(&str, &str); 6] = [
    ("/var/lib/postgresql", "postgresql"),
    ("/bitnami/postgresql", "postgresql"),
    ("/home/postgres/pgdata", "postgresql"),
    ("/var/lib/mysql", "mysql"),
    ("/bitnami/mysql", "mysql"),
    ("/bitnami/mariadb", "mariadb"),
];
/// The variables that name the user of a PostgreSQL that may read all of it.
const POSTGRES_USERS: [&str; 2] = ["POSTGRES_USER", "POSTGRESQL_USERNAME"];
/// The variables that a database's password for its dump may be in.
const PASSWORDS: [(&str, &[&str]); 3] = [
    ("postgresql", &["POSTGRESQL_POSTGRES_PASSWORD", "POSTGRESQL_PASSWORD"]),
    ("mysql", &["MYSQL_ROOT_PASSWORD", "MYSQL_ROOT_PASSWORD_FILE"]),
    (
        "mariadb",
        &[
            "MARIADB_ROOT_PASSWORD",
            "MYSQL_ROOT_PASSWORD",
            "MARIADB_ROOT_PASSWORD_FILE",
            "MYSQL_ROOT_PASSWORD_FILE",
        ],
    ),
];

// ---------------------------
//   Names
// ---------------------------
/// The name of one of RUNTIMES, for a person.
pub fn runtime_name(runtime: &str) -> &'static str {
    if runtime == "podman" { "Podman" } else { "Docker" }
}

/// The name of a kind of database (config::DB_KINDS), for a person.
pub fn database_name(kind: &str) -> &'static str {
    match kind {
        "postgresql" => "PostgreSQL",
        "mysql" => "MySQL",
        _ => "MariaDB",
    }
}

// ---------------------------
//   Sockets
// ---------------------------
/// Where Docker and Podman are asked: root's choice, never the page's.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Sockets {
    /// The path of each, by its name; one that is not here is never asked.
    paths: BTreeMap<&'static str, PathBuf>,
    /// Those that a variable names.
    given: Vec<&'static str>,
    /// Whether root lets no plan stop its containers (STOP_CONTAINERS=false).
    pub no_stop: bool,
}

// ---------------------------
//   Sockets impl
// ---------------------------
impl Sockets {
    /// Read DOCKER_SOCKET and PODMAN_SOCKET: an absolute path (unix:// may be before it), or none; and STOP_CONTAINERS.
    pub fn from_env(env: &Env) -> Result<Self, String> {
        let mut sockets = Self {
            no_stop: !env_flag(env, "STOP_CONTAINERS", true),
            ..Self::default()
        };
        for (runtime, variable, usual) in SOCKETS {
            let text = env_text(env, variable);
            let path = match text.strip_prefix("unix://").unwrap_or(text) {
                "" => usual,
                NOBODY => continue,
                path if path.starts_with('/') && !path.ends_with('/') => path,
                _ => {
                    return Err(format!(
                        "{variable} must be the absolute path of a socket, or {NOBODY}, not {text}"
                    ));
                }
            };
            if !text.is_empty() {
                sockets.given.push(runtime);
            }
            sockets.paths.insert(runtime, PathBuf::from(path));
        }
        Ok(sockets)
    }

    /// Those of the tests: runtime at path.
    #[cfg(test)]
    pub fn of(paths: &[(&'static str, &Path)]) -> Self {
        Self {
            paths: paths.iter().map(|(runtime, path)| (*runtime, path.to_path_buf())).collect(),
            given: Vec::new(),
            no_stop: false,
        }
    }

    /// The path of the socket of runtime; None when it is never asked.
    pub fn path(&self, runtime: &str) -> Option<&Path> {
        self.paths.get(runtime).map(PathBuf::as_path)
    }

    /// Whether root named the socket of runtime: its program would ask another one.
    pub fn given(&self, runtime: &str) -> bool {
        self.given.contains(&runtime)
    }

    /// Whether somebody listens on the socket of runtime: systemd leaves the file of one it closed.
    /// Asked, a daemon that systemd starts when needed is started.
    pub fn answers(&self, runtime: &str) -> bool {
        self.there(runtime)
            .is_some_and(|path| std::os::unix::net::UnixStream::connect(path).is_ok())
    }

    /// The socket of runtime, when there is one there.
    pub fn there(&self, runtime: &str) -> Option<&Path> {
        use std::os::unix::fs::FileTypeExt as _;
        self.path(runtime)
            .filter(|path| std::fs::metadata(path).is_ok_and(|found| found.file_type().is_socket()))
    }
}

// ---------------------------
//   Here
// ---------------------------
/// Where this service runs, which says what the paths of a daemon are for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Here {
    /// On the machine: they are the same.
    Machine,
    /// In a container, by its ID when it can be told: only what it was given of the machine is
    /// there, and at another path.
    Container(Option<String>),
}

// ---------------------------
//   Here impl
// ---------------------------
impl Here {
    /// Look at root ("/") and at this process's mountinfo.
    pub fn look(root: &Path, mountinfo: &str) -> Self {
        if root.join(".dockerenv").exists() || root.join("run/.containerenv").exists() {
            Self::Container(own_id(mountinfo))
        } else {
            Self::Machine
        }
    }
}

// ---------------------------
//   own_id
// ---------------------------
/// The ID of the container a process runs in: both programs mount these files in it from a folder
/// of theirs that has it for name.
fn own_id(mountinfo: &str) -> Option<String> {
    mountinfo.lines().find_map(|line| {
        let mut fields = line.split(' ').skip(3);
        let (from, at) = (fields.next()?, fields.next()?);
        let its = ["/etc/hostname", "/etc/hosts", "/etc/resolv.conf"].contains(&at);
        let mut folders = from.split('/').filter(|_| its);
        folders.find(|name| name.len() == 64 && ID.is_match(name)).map(str::to_string)
    })
}

// ---------------------------
//   Holds
// ---------------------------
/// What a folder of a container is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Holds {
    /// What the container keeps, or was set up with.
    Data,
    /// The files of the database it runs: its dump is what to back up.
    Database,
    /// What it was made from: the file of docker compose, and its variables.
    Recipe,
    /// Something of the machine it was lent: a socket, the time zone, the whole disk.
    Machine,
}

// ---------------------------
//   Folder
// ---------------------------
/// A folder, or a file, of the machine that a container has.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Folder {
    /// Where it is for this service, its links followed: what a plan backs up. When this service
    /// cannot see it, where it is on the machine.
    pub path: String,
    /// Where the filesystem it is on begins, going up from it: a plan that stays on one
    /// (one_file_system) gets to it from there on alone.
    pub filesystem: String,
    /// The volume it is, by its name, "" for one that has none; null for a folder of the machine.
    pub volume: Option<String>,
    /// Where the container has it, "" for what the container was made from.
    pub inside: String,
    /// What it is.
    pub holds: Holds,
    /// Whether the container may write to it.
    pub writes: bool,
    /// Why a plan cannot back it up, "" when it can: outside (of BACKUP_ROOTS), missing, away (a
    /// disk or a share that is mounted only while the container runs, and is not now), unseen (this
    /// service runs in a container that was not given it).
    pub problem: &'static str,
}

// ---------------------------
//   Database
// ---------------------------
/// The database a container runs, with what its dump needs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Database {
    /// One of config::DB_KINDS.
    pub kind: &'static str,
    /// The user that may read all of it.
    pub user: String,
    /// The variable of the container that its password is in, "" when none is needed. Its value
    /// is not kept, and never told.
    pub password: String,
}

// ---------------------------
//   Ties
// ---------------------------
/// What binds a container to others, for who stops it and starts it again.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Ties {
    /// The container whose network it uses, by its ID or its name; "" with a network of its own. None when its
    /// daemon does not say it in the list: Podman does so only of one that is asked for alone (learn_networks).
    pub network: Option<String>,
    /// The service of a swarm that it is a task of, "" for none.
    pub swarm: String,
    /// Its service, in its project of docker compose.
    pub service: String,
    /// The services of that project that run before it does (depends_on).
    pub after: Vec<String>,
}

// ---------------------------
//   Ties impl
// ---------------------------
impl Ties {
    /// Read those of one of a daemon's list.
    fn read(told: &Value) -> Self {
        let label = |name: &str| told["Labels"][name].as_str().unwrap_or_default();
        let network = told["HostConfig"]["NetworkMode"].as_str().map(still::network_of);
        // Each with what it waits for: "db:service_healthy:true,cache:service_started:false".
        let after = label("com.docker.compose.depends_on").split(',');
        let after = after.map(|one| one.split(':').next().unwrap_or_default().trim());
        Self {
            network,
            swarm: label("com.docker.swarm.service.name").to_string(),
            service: label("com.docker.compose.service").to_string(),
            after: after.filter(|service| !service.is_empty()).map(str::to_string).collect(),
        }
    }
}

// ---------------------------
//   Container
// ---------------------------
/// A container of this machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Container {
    /// Its ID.
    #[serde(skip)]
    pub id: String,
    /// One of RUNTIMES.
    pub runtime: &'static str,
    /// Its name.
    pub name: String,
    /// The image it was made from.
    pub image: String,
    /// What it does now, as its daemon says it (running, exited, created).
    pub state: String,
    /// The project of docker compose, or the stack, it is part of; "" for none.
    pub project: String,
    /// The database it runs, if it does.
    pub database: Option<Database>,
    /// What it has of the machine.
    pub folders: Vec<Folder>,
    /// What binds it to others.
    #[serde(skip)]
    pub ties: Ties,
}

// ---------------------------
//   Container impl
// ---------------------------
impl Container {
    /// Whether it runs now, or its daemon is about to start it once more.
    pub fn runs(&self) -> bool {
        ["running", "restarting"].contains(&self.state.as_str())
    }

    /// Whether text names it, as another one does whose network it is: by its name, or by its ID or the first
    /// letters of it.
    pub fn is_called(&self, text: &str) -> bool {
        self.name == text || text.len() >= SHORT_ID && self.id.starts_with(text)
    }

    /// Whether it uses the network of another one.
    fn is_on(&self, other: &Self) -> bool {
        self.ties.network.as_deref().is_some_and(|network| other.is_called(network))
    }

    /// Whether it needs another one to run: it uses the network of that one, or its project says so.
    fn needs(&self, other: &Self) -> bool {
        let together = !self.project.is_empty() && self.project == other.project;
        self.runtime == other.runtime && (self.is_on(other) || together && self.ties.after.contains(&other.ties.service))
    }
}

// ---------------------------
//   Runtime
// ---------------------------
/// Whether a daemon told its containers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Runtime {
    /// ok; none (neither its program nor its socket is here), off (the program is here, and nobody
    /// answers), denied, silent (anything else); unset (root wants it not asked).
    pub state: &'static str,
    /// Why it told nothing, in words, "" when it told.
    pub text: String,
}

// ---------------------------
//   Told
// ---------------------------
/// The containers of this machine, and who told them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Told {
    /// Whether this service runs in a container itself, and sees only what it was given.
    pub inside: bool,
    /// What is known of that container.
    pub own: Own,
    /// Each of RUNTIMES.
    pub runtimes: BTreeMap<&'static str, Runtime>,
    /// Those of a project together, the others last; by daemon, then by name.
    pub containers: Vec<Container>,
    /// Where the folders of the plans are, of those that are not where they are written: with a
    /// link in their path, where it leads; "" for one that is a link itself, which restic saves
    /// alone.
    pub leads: BTreeMap<String, String>,
}

// ---------------------------
//   Own
// ---------------------------
/// The container that QuickRest itself runs in, which it never stops.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Own {
    /// It runs in none.
    #[default]
    None,
    /// It is not among those told.
    Known {
        /// Its daemon, one of RUNTIMES.
        runtime: &'static str,
        /// Its ID.
        id: String,
        /// The one whose network it uses, as Ties has it.
        network: Option<String>,
    },
    /// It runs in one, and which of them it is nobody can tell.
    Unknown,
}

// ---------------------------
//   Own impl
// ---------------------------
impl Own {
    /// What is known of it before it is found among the others.
    fn of(here: &Here) -> Self {
        match here {
            Here::Machine => Self::None,
            Here::Container(_) => Self::Unknown,
        }
    }
}

// ---------------------------
//   Told impl
// ---------------------------
impl Told {
    /// Where a folder of a plan really is; None for one that is a link.
    fn real<'a>(&'a self, written: &'a str) -> Option<&'a str> {
        let real = self.leads.get(written).map_or(written, String::as_str);
        Some(real).filter(|real| !real.is_empty())
    }
}

// ---------------------------
//   Gap
// ---------------------------
/// Something of the containers a plan was made for that no plan backs up.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Gap {
    /// The container, as a plan names it; for gone and silent, what the plan names.
    pub container: String,
    /// folder (it keeps data there), away (there too, and nothing is mounted there now), dump (it
    /// runs a database), gone (there is no such container any more), silent (its daemon did not tell).
    pub code: &'static str,
    /// The folder; the kind of the database; what the daemon said.
    pub what: String,
}

// ---------------------------
//   Gap impl
// ---------------------------
impl Gap {
    /// In words, for the log and the notifications.
    pub fn text(&self) -> String {
        let (runtime, name) = self.container.split_once(':').unwrap_or(("", &self.container));
        let (runtime, what) = (runtime_name(runtime), &self.what);
        match (self.code, name.strip_suffix("/*")) {
            ("folder", _) => format!("{name} keeps data in {what}, and no plan backs it up"),
            ("away", _) => {
                format!("{name} keeps data in {what}, which is mounted only while it runs, and is not now")
            }
            ("dump", _) => {
                format!("{name} runs a database ({}), and no plan makes its dump", database_name(what))
            }
            ("gone", None) => format!("{runtime} has no container {name} any more"),
            ("gone", Some(project)) => format!("{runtime} has no container of {project} any more"),
            _ => format!("{runtime} did not tell its containers: {what}"),
        }
    }
}

// ---------------------------
//   Raw
// ---------------------------
/// A mount of a container, as its daemon tells it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Mounted {
    /// The volume, "" for one without a name; None for a folder of the machine.
    volume: Option<String>,
    /// Its path on the machine.
    source: String,
    /// Its path in the container.
    inside: String,
    /// Whether the container may only read it.
    read_only: bool,
    /// Whether it is mounted on the machine only while a container that has it runs.
    passing: bool,
}

/// What a volume made with options of its own is (docker volume create --opt, driver_opts in
/// compose.yaml): its daemon mounts it at its place when a container that has it starts, and takes
/// it away when that stops.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Kept {
    /// A folder of the machine, that is always there.
    Folder(String),
    /// A disk, a share, or what a driver that is not the daemon's own brings.
    Passing,
    /// Memory, which is nowhere to back up.
    Memory,
}

// ---------------------------
//   Kept impl
// ---------------------------
impl Kept {
    /// What each of the volumes a daemon tells is, by its place on the machine: those with nothing
    /// of their own are not there.
    fn of(told: &Value) -> BTreeMap<String, Self> {
        let volumes = told["Volumes"].as_array().into_iter().flatten();
        let read = |volume: &Value| {
            let option = |name: &str| volume["Options"][name].as_str().unwrap_or_default();
            let binds = option("o").split(',').any(|word| ["bind", "rbind"].contains(&word));
            let own = volume["Driver"].as_str() == Some("local");
            let kept = match option("type") {
                "tmpfs" | "ramfs" => Self::Memory,
                _ if binds => clean_path(option("device")).map_or(Self::Passing, Self::Folder),
                _ if !own || !option("device").is_empty() => Self::Passing,
                _ => return None,
            };
            Some((clean_path(volume["Mountpoint"].as_str()?)?, kept))
        };
        volumes.filter_map(read).collect()
    }
}

/// A container as its daemon tells it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Raw {
    /// What is told of it, its folders not yet looked at.
    told: Container,
    /// Its mounts.
    mounts: Vec<Mounted>,
    /// The files it was made from, where they are on the machine: some may not be there.
    recipe: Vec<String>,
    /// Where it keeps the files of its database, inside; more than one may be.
    keeps: Vec<String>,
}

// ---------------------------
//   Raw impl
// ---------------------------
impl Raw {
    /// Read one of the list of runtime; None for something that no plan could name.
    fn read(runtime: &'static str, told: &Value) -> Option<Self> {
        let text = |value: &Value| value.as_str().map(str::to_string).unwrap_or_default();
        // Its own name has one slash; what others linked to it call it has more.
        let mut names = told["Names"].as_array()?.iter().filter_map(Value::as_str);
        let name = names.find_map(|name| Some(name.strip_prefix('/').unwrap_or(name)).filter(|name| NAMED.is_match(name)))?;
        if OF_A_POD.is_match(name) {
            return None;
        }
        let id = text(&told["Id"]);
        let label = |name: &str| told["Labels"][name].as_str().unwrap_or_default();
        // The containers of a service of a swarm have other names after each update: its own stays.
        let projects = [
            "com.docker.compose.project",
            "io.podman.compose.project",
            "com.docker.stack.namespace",
            "com.docker.swarm.service.name",
        ];
        let project = projects.iter().map(|name| label(name)).find(|name| NAMED.is_match(name));
        let folder = label("com.docker.compose.project.working_dir");
        let listed = |name: &str| label(name).split(',').map(str::to_string).collect::<Vec<_>>();
        let mut recipe = listed("com.docker.compose.project.config_files");
        recipe.extend(listed("com.docker.compose.project.environment_file"));
        if !folder.is_empty() {
            recipe.push(format!("{folder}/.env"));
        }
        // Docker gives them in no order, another one each time: the volumes first, that have a name.
        let mounts = told["Mounts"].as_array().into_iter().flatten().take(MAX_FOLDERS);
        let mut mounts: Vec<Mounted> = mounts.filter_map(Mounted::read).collect();
        mounts.sort_by(|a, b| (a.volume.is_none(), &a.inside).cmp(&(b.volume.is_none(), &b.inside)));
        let state = text(&told["State"]);
        ID.is_match(&id).then(|| Self {
            told: Container {
                id,
                runtime,
                name: name.to_string(),
                image: short_image(told["Image"].as_str().unwrap_or_default()),
                state: Some(state)
                    .filter(|state| state.len() < 20 && state.bytes().all(|b| b.is_ascii_lowercase()))
                    .unwrap_or_default(),
                project: project.unwrap_or_default().to_string(),
                database: None,
                folders: Vec::new(),
                ties: Ties::read(told),
            },
            mounts,
            recipe: recipe.iter().filter_map(|path| clean_path(path)).collect(),
            keeps: Vec::new(),
        })
    }

    /// Note of its volumes what they are, of those with options of their own.
    fn place(&mut self, kept: &BTreeMap<String, Kept>) {
        self.mounts.retain_mut(|mount| {
            match kept.get(&mount.source).filter(|_| mount.volume.is_some()) {
                Some(Kept::Memory) => return false,
                Some(Kept::Folder(folder)) => mount.source.clone_from(folder),
                Some(Kept::Passing) => mount.passing = true,
                None => {}
            }
            true
        });
    }

    /// The kind of the database it seems to run, "" for none: by its image, or by where it keeps
    /// something it may write.
    fn seems(&self) -> &'static str {
        let name = self.told.image.rsplit('/').next().unwrap_or_default().to_lowercase();
        let name = name.split(':').next().unwrap_or_default();
        if NOT_DATABASES.iter().any(|word| name.contains(word)) {
            return "";
        }
        let by_image = IMAGES.iter().find(|(word, _)| name.contains(word)).map(|(_, kind)| *kind);
        let keeps = |at: &str| {
            self.mounts
                .iter()
                .any(|mount| !mount.read_only && within(&mount.inside, &[at]))
        };
        by_image
            .or_else(|| DATA.iter().find(|(at, _)| keeps(at)).map(|(_, kind)| *kind))
            .unwrap_or_default()
    }

    /// Note the database it runs, of a kind it seemed to, with what its environment says of it.
    /// Of a password only the variable's name is kept.
    fn runs(&mut self, kind: &'static str, whole: &Value) {
        let variables: Vec<(&str, &str)> = whole["Config"]["Env"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|one| one.as_str()?.split_once('='))
            .filter(|(_, value)| !value.is_empty())
            .collect();
        let value = |name: &str| variables.iter().find(|(known, _)| *known == name).map(|(_, value)| *value);
        // MariaDB keeps its files where MySQL does, and takes its variables too.
        let kind = match kind {
            "mysql" if variables.iter().any(|(name, _)| name.starts_with("MARIADB_")) => "mariadb",
            kind => kind,
        };
        let user = if kind == "postgresql" {
            let named = POSTGRES_USERS.iter().find_map(|name| value(name));
            named.filter(|user| NAMED.is_match(user)).unwrap_or("postgres")
        } else {
            "root"
        };
        let passwords = PASSWORDS
            .iter()
            .find(|(of, _)| *of == kind)
            .map_or(&[][..], |(_, names)| *names);
        let password = passwords.iter().find(|name| value(name).is_some());
        self.told.database = Some(Database {
            kind,
            user: user.to_string(),
            password: password.map(|name| (*name).to_string()).unwrap_or_default(),
        });
        self.keeps = DATA.iter().map(|(at, _)| (*at).to_string()).collect();
        self.keeps.extend(value("PGDATA").and_then(clean_path));
    }
}

// ---------------------------
//   Mounted impl
// ---------------------------
impl Mounted {
    /// Read one of a container: a volume or a folder of the machine. The others (memory, a part
    /// of an image) are nowhere to back up.
    fn read(told: &Value) -> Option<Self> {
        let kind = told["Type"].as_str().unwrap_or_default();
        // A volume without a name has a long one that says nothing.
        let name = told["Name"].as_str().filter(|name| printable(name) && !ID.is_match(name));
        Some(Self {
            volume: match kind {
                "volume" => Some(clip(name.unwrap_or_default(), IMAGE_SHOWN)),
                "bind" => None,
                _ => return None,
            },
            source: clean_path(told["Source"].as_str()?)?,
            inside: clean_path(told["Destination"].as_str()?)?,
            read_only: told["RW"].as_bool() == Some(false),
            passing: false,
        })
    }
}

// ---------------------------
//   short_image
// ---------------------------
/// The name of an image as one reads it: without Docker's own registry, that everybody means, and
/// without the digest; the first letters of the ID for one that has no name any more.
fn short_image(image: &str) -> String {
    let image = ["docker.io/library/", "docker.io/", "localhost/"]
        .iter()
        .find_map(|start| image.strip_prefix(start))
        .unwrap_or(image);
    if !printable(image) {
        return String::new();
    }
    match image.split_once('@') {
        Some((name, _)) => clip(name, IMAGE_SHOWN),
        None if image.starts_with("sha256:") => clip(image, 19),
        None => clip(image, IMAGE_SHOWN),
    }
}

// ---------------------------
//   Containers
// ---------------------------
/// Looks at the containers of this machine.
pub struct Containers {
    /// The sockets, the roots, the programs installed.
    store: Arc<Store>,
    /// Which folders are told by their path alone.
    disks: Arc<Watch>,
    /// Where this service runs.
    here: Here,
    /// One look at a time: one that waits for a disk that does not answer holds the others up for
    /// LOOK_TIME at most, and never more than one thread.
    turn: Arc<tokio::sync::Semaphore>,
}

// ---------------------------
//   Containers impl
// ---------------------------
impl Containers {
    /// For the sockets, the roots and the programs of store.
    pub fn new(store: Arc<Store>, disks: Arc<Watch>, here: Here) -> Self {
        Self {
            store,
            disks,
            here,
            turn: Arc::new(tokio::sync::Semaphore::new(1)),
        }
    }

    /// The containers there are now.
    pub async fn look(&self) -> Told {
        let looked = tokio::time::timeout(LOOK_TIME, self.look_whole()).await;
        looked.unwrap_or_else(|_| {
            let why = format!("the look at its containers did not end in {} seconds", LOOK_TIME.as_secs());
            let silent = |runtime| (runtime, Runtime::new("silent", &why));
            Told {
                inside: self.here != Here::Machine,
                own: Own::of(&self.here),
                runtimes: RUNTIMES.into_iter().map(silent).collect(),
                containers: Vec::new(),
                leads: BTreeMap::new(),
            }
        })
    }

    /// The same, for as long as it takes.
    async fn look_whole(&self) -> Told {
        let turn = Arc::clone(&self.turn).acquire_owned().await.expect("never closed");
        let sockets = self.store.sockets();
        // One may be the other under its name, for the programs that know only that one.
        let one = |runtime: &str| sockets.path(runtime).map(realpath);
        let both = one("docker").is_some() && one("docker") == one("podman");
        let (docker, podman) = tokio::join!(
            async {
                if both {
                    Err(Runtime::new("none", "its socket is Podman's"))
                } else {
                    self.ask(&sockets, "docker").await
                }
            },
            self.ask(&sockets, "podman"),
        );
        let (disks, roots, here) = (Arc::clone(&self.disks), self.store.roots.backup.clone(), self.here.clone());
        let config = self.store.config();
        let looked = tokio::task::spawn_blocking(move || {
            let _turn = turn;
            let mut told = Told {
                inside: here != Here::Machine,
                own: Own::of(&here),
                runtimes: BTreeMap::new(),
                containers: Vec::new(),
                leads: leads(&config, &disks),
            };
            for (runtime, answer) in RUNTIMES.into_iter().zip([docker, podman]) {
                let state = match answer {
                    Ok(raws) => {
                        let machine = Machine::of(&here, &raws, &roots, &disks);
                        if let Some(own) = raws.iter().find(|raw| raw.told.id == machine.own) {
                            told.own = Own::Known {
                                runtime,
                                id: machine.own.clone(),
                                network: own.told.ties.network.clone(),
                            };
                        }
                        told.containers.extend(machine.look(raws));
                        Runtime::new("ok", "")
                    }
                    Err(state) => state,
                };
                told.runtimes.insert(runtime, state);
            }
            told.containers.sort_by_cached_key(|one| {
                (
                    one.project.is_empty(),
                    one.project.to_lowercase(),
                    one.runtime,
                    one.name.to_lowercase(),
                )
            });
            told
        });
        looked.await.expect("does not panic")
    }

    /// Find out whose network each container that runs uses, and QuickRest's own, of those of whom the list does not
    /// say it. One that cannot be asked has a network of its own, as far as anybody knows.
    pub async fn learn_networks(&self, told: &mut Told) {
        let sockets = self.store.sockets();
        let ask = async |runtime: &str, id: &str| {
            let now = Now::of(sockets.path(runtime)?, id).await;
            now.ok().flatten().map(|now| now.network)
        };
        let unsaid = told
            .containers
            .iter_mut()
            .filter(|one| one.runs() && one.ties.network.is_none());
        let each = async |one: &mut Container| {
            one.ties.network = ask(one.runtime, &one.id).await.or_else(|| Some(String::new()));
        };
        futures_util::stream::iter(unsaid).for_each_concurrent(AT_ONCE, each).await;
        if let Own::Known { runtime, id, network } = &mut told.own
            && network.is_none()
        {
            *network = ask(runtime, id).await;
        }
    }

    /// Ask one of them for its containers and, of those that seem to run a database, for what they
    /// were given; else why it told nothing.
    async fn ask(&self, sockets: &Sockets, runtime: &'static str) -> Result<Vec<Raw>, Runtime> {
        let Some(socket) = sockets.path(runtime) else {
            return Err(Runtime::new("unset", "root wants it not asked"));
        };
        let programs = self.store.dump_programs();
        let installed = !match runtime {
            "docker" => programs.docker,
            _ => programs.podman,
        }
        .is_empty();
        let why = |silence: Silence| {
            let state = match silence {
                Silence::Absent if !installed => "none",
                Silence::Absent | Silence::Stopped => "off",
                Silence::Denied => "denied",
                Silence::Slow(_) | Silence::Failed(_) => "silent",
            };
            Runtime::new(state, &silence.text())
        };
        let (status, list) = daemon::ask(socket, Method::GET, "/containers/json?all=1", None)
            .await
            .map_err(why)?;
        let Some(list) = list.as_array().filter(|_| status == 200) else {
            return Err(Runtime::new("silent", &daemon::refusal(status, &list)));
        };
        let mut raws: Vec<Raw> = list
            .iter()
            .take(MAX_CONTAINERS)
            .filter_map(|told| Raw::read(runtime, told))
            .collect();
        // Of a service of a swarm the tasks that came before are kept too, stopped.
        let running: Vec<String> = raws
            .iter()
            .filter(|raw| raw.told.state == "running")
            .map(|raw| raw.told.ties.swarm.clone())
            .collect();
        raws.retain(|raw| {
            let swarm = &raw.told.ties.swarm;
            swarm.is_empty() || raw.told.state == "running" || !running.contains(swarm)
        });
        if raws.iter().flat_map(|raw| &raw.mounts).any(|mount| mount.volume.is_some()) {
            // A daemon that does not tell them has told where they are all the same.
            let volumes = daemon::ask(socket, Method::GET, "/volumes", None).await;
            let kept = Kept::of(&volumes.map(|(_, volumes)| volumes).unwrap_or_default());
            for raw in &mut raws {
                raw.place(&kept);
            }
        }
        let databases = raws.iter_mut().filter_map(|raw| {
            let kind = raw.seems();
            (!kind.is_empty()).then_some((raw, kind))
        });
        let ask = async |(raw, kind): (&mut Raw, &'static str)| {
            let path = format!("/containers/{}/json", raw.told.id);
            // One that went away meanwhile, or that nothing is told of, still runs what it seems to.
            let whole = daemon::ask(socket, Method::GET, &path, None).await;
            raw.runs(kind, &whole.map(|(_, whole)| whole).unwrap_or_default());
        };
        futures_util::stream::iter(databases).for_each_concurrent(AT_ONCE, ask).await;
        Ok(raws)
    }
}

// ---------------------------
//   leads
// ---------------------------
/// Told::leads, of the plans of config. Of what is on a share its path is taken as it is.
fn leads(config: &Config, disks: &Watch) -> BTreeMap<String, String> {
    let written = config.plans.iter().flat_map(|plan| &plan.paths);
    let here = written.filter(|path| !disks.told_by_path(path));
    here.filter_map(|path| {
        let real = if is_link(path) { String::new() } else { real_path(path) };
        (real != *path).then(|| (path.clone(), real))
    })
    .collect()
}

/// Whether a path is a link itself.
fn is_link(path: &str) -> bool {
    #[cfg(test)]
    crate::alive::tests::nobody_waits_at(Path::new(path));
    std::fs::symlink_metadata(path).is_ok_and(|found| found.is_symlink())
}

/// Where a path that is not there would be, when a link on its way leads to an absolute path.
fn led_away(path: &str) -> Option<String> {
    #[cfg(test)]
    crate::alive::tests::nobody_waits(Path::new(path));
    if std::fs::metadata(path).is_ok() {
        return None;
    }
    // From the top: what comes after a link is behind it.
    let mut parts: Vec<&Path> = Path::new(path).ancestors().collect();
    parts.reverse();
    let link = parts.into_iter().find(|part| part.to_str().is_some_and(is_link))?;
    let target = std::fs::read_link(link).ok().filter(|target| target.is_absolute())?;
    let whole = target.join(Path::new(path).strip_prefix(link).ok()?);
    clean_path(whole.to_str()?)
}

/// A path with its links followed.
fn real_path(path: &str) -> String {
    realpath(Path::new(path)).to_string_lossy().into_owned()
}

/// What path is called when from, which it is or is in, is called to; None when it is not there.
fn moved(path: &str, from: &str, to: &str) -> Option<String> {
    let rest = Path::new(path).strip_prefix(from).ok()?;
    // Joined to nothing, a slash would be left at its end.
    let whole = if rest.as_os_str().is_empty() {
        PathBuf::from(to)
    } else {
        Path::new(to).join(rest)
    };
    whole.to_str().map(str::to_string)
}

// ---------------------------
//   Runtime impl
// ---------------------------
impl Runtime {
    /// A state with its words.
    fn new(state: &'static str, text: &str) -> Self {
        Self {
            state,
            text: clip(text, 300),
        }
    }
}

// ---------------------------
//   Machine
// ---------------------------
/// The machine as this service sees it, for the folders of its containers.
struct Machine<'a> {
    /// Whether this service runs in a container.
    inside: bool,
    /// Its own container, when it runs in one: None when it does and nobody can tell which.
    given: Option<Vec<(String, String)>>,
    /// Its own ID, "" on the machine.
    own: String,
    /// BACKUP_ROOTS.
    roots: &'a [String],
    /// Which folders are told by their path alone.
    disks: &'a Watch,
}

// ---------------------------
//   Machine impl
// ---------------------------
impl<'a> Machine<'a> {
    /// Seen from here, where raws are the containers of the daemon asked.
    fn of(here: &Here, raws: &[Raw], roots: &'a [String], disks: &'a Watch) -> Self {
        let own = match here {
            Here::Machine => String::new(),
            Here::Container(id) => id.clone().unwrap_or_default(),
        };
        let given = match here {
            Here::Machine => Some(vec![("/".to_string(), "/".to_string())]),
            Here::Container(_) => raws.iter().find(|raw| raw.told.id == own).map(|raw| {
                let mounts = raw.mounts.iter();
                mounts.map(|mount| (mount.source.clone(), mount.inside.clone())).collect()
            }),
        };
        Self {
            inside: *here != Here::Machine,
            given,
            own,
            roots,
            disks,
        }
    }

    /// Where a path of the machine is for this service, and what it is on the machine: another one
    /// when a link in a folder given to a container leads out of it, as the machine has it.
    fn found(&self, path: &str) -> (Option<String>, String) {
        let mut path = path.to_string();
        for _ in 0..LINKS {
            let seen = self.seen(&path);
            // Nobody looks into a share: its server may be off.
            let looked = seen.as_deref().filter(|path| self.inside && !self.disks.told_by_path(path));
            let away = looked.and_then(led_away);
            let Some(target) = away else { return (seen, path) };
            path = target;
        }
        (self.seen(&path), path)
    }

    /// Where a path of the machine is for this service.
    fn seen(&self, path: &str) -> Option<String> {
        let given = self.given.as_ref()?.iter().filter(|(source, _)| within(path, &[source]));
        let (source, inside) = given.max_by_key(|(source, _)| source.len())?;
        moved(path, source, inside)
    }

    /// The containers with their folders; its own is not one to back up from here.
    fn look(&self, raws: Vec<Raw>) -> Vec<Container> {
        let others = raws.into_iter().filter(|raw| self.own.is_empty() || raw.told.id != self.own);
        others
            .map(|raw| {
                let mut folders: Vec<Folder> = Vec::new();
                for mount in &raw.mounts {
                    let folder = self.folder(mount, &raw);
                    if !folders.iter().any(|known| known.path == folder.path) {
                        folders.push(folder);
                    }
                }
                // Of what it was made from only what is there: the names come from labels. On a share
                // it is not looked for.
                let there = |path: &String| !self.disks.told_by_path(path) && Path::new(path).is_file();
                for path in &raw.recipe {
                    let Some(path) = self.seen(path).filter(there).map(|path| real_path(&path)) else {
                        continue;
                    };
                    if !folders.iter().any(|known| known.path == path) {
                        folders.push(Folder {
                            problem: self.problem(&path),
                            filesystem: self.disks.filesystem(&path),
                            path,
                            volume: None,
                            inside: String::new(),
                            holds: Holds::Recipe,
                            writes: false,
                        });
                    }
                }
                Container { folders, ..raw.told }
            })
            .collect()
    }

    /// A mount of a container as a folder to back up, or not.
    fn folder(&self, mount: &Mounted, raw: &Raw) -> Folder {
        let (seen, source) = self.found(&mount.source);
        // What nobody can look into without waiting is a folder: only those are shared or mounted.
        let by_path = seen.as_deref().is_some_and(|path| self.disks.told_by_path(path));
        let there = seen.as_deref().filter(|_| !by_path).map(std::fs::metadata);
        let is_data = there
            .as_ref()
            .is_none_or(|found| found.as_ref().is_ok_and(|found| found.is_dir() || found.is_file()));
        let missing = matches!(there, Some(Err(_)));
        let of_the_machine =
            OF_THE_MACHINE.contains(&source.as_str()) || within(&source, &TREES_OF_THE_MACHINE) || (!is_data && !missing);
        // Where the image keeps its database; or all it may write, when none of it is there.
        let of_the_database = |mount: &Mounted| {
            let related = |at: &String| within(&mount.inside, &[at]) || within(at, &[&mount.inside]);
            raw.keeps.iter().any(related)
        };
        let known = raw.mounts.iter().any(of_the_database);
        let holds = if of_the_machine {
            Holds::Machine
        } else if raw.told.database.is_some() && !mount.read_only && (of_the_database(mount) || !known) {
            Holds::Database
        } else {
            Holds::Data
        };
        // restic saves a link as a link, also one halfway: where it leads is what the container has.
        let path = match &seen {
            Some(path) if !by_path && holds != Holds::Machine => real_path(path),
            Some(path) => path.clone(),
            None => source,
        };
        let problem = if seen.is_none() {
            "unseen"
        } else if mount.passing && !self.disks.mounted(&path) {
            "away"
        } else if missing {
            "missing"
        } else {
            self.problem(&path)
        };
        Folder {
            filesystem: if problem.is_empty() || problem == "outside" {
                self.disks.filesystem(&path)
            } else {
                "/".into()
            },
            path,
            volume: mount.volume.clone(),
            inside: mount.inside.clone(),
            holds,
            writes: !mount.read_only,
            problem,
        }
    }

    /// Why a path that is there cannot be backed up, "" when it can.
    fn problem(&self, path: &str) -> &'static str {
        if within(path, self.roots) && (self.disks.told_by_path(path) || real_within(path, self.roots)) {
            ""
        } else {
            "outside"
        }
    }
}

// ---------------------------
//   Watched
// ---------------------------
/// What a plan names: a container, or all those of a project.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Watched<'a> {
    /// One of RUNTIMES.
    runtime: &'a str,
    /// The name.
    name: &'a str,
    /// Whether it is a project's.
    project: bool,
}

// ---------------------------
//   Watched impl
// ---------------------------
impl<'a> Watched<'a> {
    /// Read one of Plan::containers.
    fn read(text: &'a str) -> Option<Self> {
        let (runtime, name) = text.split_once(':')?;
        Some(match name.strip_suffix("/*") {
            Some(name) => Self {
                runtime,
                name,
                project: true,
            },
            None => Self {
                runtime,
                name,
                project: false,
            },
        })
    }
}

// ---------------------------
//   is_named
// ---------------------------
/// Whether what a plan names (one of Plan::containers) is a container of runtime: by its name, or
/// as one of its project.
pub fn is_named(named: &str, runtime: &str, name: &str, project: &str) -> bool {
    Watched::read(named).is_some_and(|one| one.runtime == runtime && one.name == if one.project { project } else { name })
}

// ---------------------------
//   exact_path
// ---------------------------
/// The path an exclude pattern stands for, when it is one path and no more; as the page reads it.
fn exact_path(pattern: &str) -> Option<String> {
    if !pattern.starts_with('/') {
        return None;
    }
    let mut path = String::with_capacity(pattern.len());
    let mut letters = pattern.chars();
    while let Some(letter) = letters.next() {
        match letter {
            '\\' => path.extend(letters.next()),
            '*' | '?' | '[' => return None,
            letter => path.push(letter),
        }
    }
    clean_path(&path)
}

/// The exclude pattern that stands for one path, as the page writes it.
pub fn pattern_of(path: &str) -> String {
    let mut pattern = String::with_capacity(path.len());
    for letter in path.chars() {
        if matches!(letter, '\\' | '*' | '?' | '[') {
            pattern.push('\\');
        }
        pattern.push(letter);
    }
    pattern
}

/// Whether a plan leaves path out by name, or something it is in.
pub fn left_out(plan: &Plan, path: &str) -> bool {
    let named = |pattern: &String| exact_path(pattern).is_some_and(|folder| within(path, &[folder]));
    plan.excludes.iter().any(named)
}

/// Whether a plan leaves a folder out by name: the one it is told with, or the one it has in a
/// folder of the plan that is written with a link in it.
fn leaves_out(plan: &Plan, folder: &Folder, told: &Told) -> bool {
    let named = |written: &String| moved(&folder.path, told.real(written)?, written);
    left_out(plan, &folder.path) || plan.paths.iter().filter_map(named).any(|name| left_out(plan, &name))
}

/// Whether a plan backs a folder up: it is in one of the plan's, where restic gets to it. It
/// follows no link, and a plan that stays on one filesystem gets to no other.
pub fn backs_up(plan: &Plan, folder: &Folder, told: &Told) -> bool {
    let holds = |written: &String| {
        told.real(written).is_some_and(|real| {
            within(&folder.path, &[real]) && (!plan.one_file_system || within(real, &[&folder.filesystem]))
        })
    };
    plan.paths.iter().any(holds) && !leaves_out(plan, folder, told)
}

/// Whether a plan makes the dump of the database of a container, named there by its name or by the
/// first letters of its ID, as both programs show it.
pub fn dumps(plan: &Plan, one: &Container) -> bool {
    let database = &plan.database;
    let named = &database.container;
    let by_id = named.len() >= SHORT_ID && one.id.starts_with(named.as_str());
    database.is_set() && database.runtime == one.runtime && (*named == one.name || by_id)
}

// ---------------------------
//   writers
// ---------------------------
/// The containers of a plan that are to stand still while its files are read, or some of them (paths, as the
/// plan writes them) are written over: those that may write there, among those that run (runs). With stopped,
/// those too that use the network of one of these, of the plan or not: it goes away with that one, and comes
/// back to them only when they are started after it.
pub fn writers<'a>(
    plan: &Plan,
    paths: &[String],
    told: &'a Told,
    stopped: bool,
    runs: &dyn Fn(&Container) -> bool,
) -> Vec<&'a Container> {
    // Where they really are, as the folders of the containers are told.
    let real = |path: &String| {
        let mut written = plan.paths.iter();
        written.find_map(|written| moved(path, written, told.real(written)?))
    };
    let at: Vec<String> = paths.iter().map(|path| real(path).unwrap_or_else(|| path.clone())).collect();
    let among = |folder: &Folder| {
        at.iter()
            .any(|path| within(&folder.path, &[path]) || within(path, &[&folder.path]))
    };
    let is_its = |one: &Container| {
        let mut names = plan.containers.iter();
        names.any(|name| is_named(name, one.runtime, &one.name, &one.project))
    };
    let writes = |one: &Container| {
        let mut kept = one
            .folders
            .iter()
            .filter(|folder| folder.writes && folder.holds != Holds::Machine);
        kept.any(|folder| among(folder) && backs_up(plan, folder, told))
    };
    let running = || told.containers.iter().filter(|one| runs(one));
    let mut chosen: Vec<&Container> = running().filter(|one| is_its(one) && writes(one)).collect();
    // One may use the network of one that uses that of another.
    let mut seen = 0;
    while stopped && seen < chosen.len() {
        let of = chosen[seen];
        let with = running().filter(|one| one.runtime == of.runtime && one.is_on(of));
        let more: Vec<&Container> = with.filter(|one| !chosen.contains(one)).collect();
        chosen.extend(more);
        seen += 1;
    }
    chosen
}

// ---------------------------
//   uncovered
// ---------------------------
/// What the containers a plan was made for keep that no plan backs up, and that this one does not
/// leave out by name.
///
/// A database is told once: its dump is enough, and so are its files where a plan was asked for
/// them. What a container was made from is not told: it can be written again.
pub fn uncovered(plan: &Plan, config: &Config, told: &Told) -> Vec<Gap> {
    let mut gaps: Vec<Gap> = Vec::new();
    let mut add = |gap: Gap| {
        if !gaps.contains(&gap) {
            gaps.push(gap);
        }
    };
    for name in &plan.containers {
        let Some(watched) = Watched::read(name) else { continue };
        let gap = |code, what: &str| Gap {
            container: name.clone(),
            code,
            what: what.to_string(),
        };
        if let Some(runtime) = told.runtimes.get(watched.runtime).filter(|runtime| runtime.state != "ok") {
            add(Gap {
                container: format!("{}:", watched.runtime),
                ..gap("silent", &runtime.text)
            });
            continue;
        }
        let is_one = |one: &&Container| is_named(name, one.runtime, &one.name, &one.project);
        let mut found = told.containers.iter().filter(is_one).peekable();
        if found.peek().is_none() {
            add(gap("gone", ""));
        }
        for one in found {
            let known = |folder: &Folder| {
                leaves_out(plan, folder, told) || config.plans.iter().any(|other| backs_up(other, folder, told))
            };
            let of = |code, what: &str| Gap {
                container: format!("{}:{}", one.runtime, one.name),
                code,
                what: what.to_string(),
            };
            for folder in one.folders.iter().filter(|folder| folder.holds == Holds::Data) {
                match folder.problem {
                    "missing" => {}
                    // Whoever has the folder has nothing of it.
                    "away" if leaves_out(plan, folder, told) => {}
                    "away" => add(of("away", &folder.path)),
                    _ if known(folder) => {}
                    _ => add(of("folder", &folder.path)),
                }
            }
            let Some(database) = &one.database else { continue };
            let files: Vec<&Folder> = one.folders.iter().filter(|folder| folder.holds == Holds::Database).collect();
            let by_files = !files.is_empty() && files.iter().all(|folder| known(folder));
            if !by_files && !config.plans.iter().any(|other| dumps(other, one)) {
                add(of("dump", database.kind));
            }
        }
    }
    gaps
}

// ---------------------------
//   document
// ---------------------------
/// What is told of the containers, for the page and the command line: {inside, runtimes, containers: each
/// with the plans that back up each folder (plans) and that dump its database (plans too),
/// uncovered: {plan: what uncovered gives}, for the plans made for some, leads: Told::leads}.
pub fn document(told: &Told, config: &Config) -> Value {
    let plans_that = |does: &dyn Fn(&Plan) -> bool| {
        let plans = config.plans.iter().filter(|plan| does(plan));
        json!(plans.map(|plan| &plan.id).collect::<Vec<_>>())
    };
    let containers = told.containers.iter().map(|one| {
        let mut value = json!(one);
        for (folder, shown) in one.folders.iter().zip(value["folders"].as_array_mut().into_iter().flatten()) {
            shown["plans"] = plans_that(&|plan| backs_up(plan, folder, told));
        }
        if one.database.is_some() {
            value["database"]["plans"] = plans_that(&|plan| dumps(plan, one));
        }
        value
    });
    let watching = config.plans.iter().filter(|plan| !plan.containers.is_empty());
    let gaps = watching.map(|plan| (plan.id.clone(), json!(uncovered(plan, config, told))));
    json!({
        "inside": told.inside,
        "runtimes": told.runtimes,
        "containers": containers.collect::<Vec<_>>(),
        "uncovered": gaps.collect::<serde_json::Map<_, _>>(),
        "leads": told.leads,
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::daemon::tests::Fake;
    use super::*;
    use crate::store::tests::{local_storage, plan_on, store_in};

    /// An ID of a container, told by its last letter.
    pub fn id(last: char) -> String {
        format!("{}{last}", "0123456789abcdef".repeat(4).split_at(63).0)
    }

    /// A container of a list as Docker writes it: named name, of image and project, with mounts
    /// (type, volume's name, path on the machine, path inside, whether it may write).
    pub fn told(last: char, name: &str, image: &str, project: &str, mounts: &[(&str, &str, &str, &str, bool)]) -> Value {
        let mounts = mounts.iter().map(|(kind, volume, source, inside, writes)| {
            let mut mount =
                json!({"Type": kind, "Source": source, "Destination": inside, "Mode": "", "RW": writes, "Propagation": ""});
            if *kind == "volume" {
                mount["Name"] = json!(volume);
                mount["Driver"] = json!("local");
            }
            mount
        });
        let labels = if project.is_empty() {
            json!({"maintainer": "somebody"})
        } else {
            json!({"com.docker.compose.project": project, "com.docker.compose.service": "x"})
        };
        json!({
            "Id": id(last), "Names": [format!("/{name}")], "Image": image, "ImageID": "sha256:0", "Created": 1,
            "Labels": labels, "State": "running", "Status": "Up 3 days", "Mounts": mounts.collect::<Vec<_>>(),
        })
    }

    /// The containers a store asks at fake, as Docker, seen from here.
    fn containers(store: &Arc<Store>, dir: &Path, fake: &Fake, here: Here) -> Containers {
        store.set_sockets(Sockets::of(&[("docker", &fake.socket)]));
        let disks = Watch::new(crate::disks::tests::paths_in(dir));
        Containers::new(Arc::clone(store), Arc::new(disks), here)
    }

    /// The folders of a container of a look: (path without dir, volume, what it holds, problem).
    fn folders<'a>(told: &'a Told, name: &str, dir: &str) -> Vec<(&'a str, Option<&'a str>, Holds, &'a str)> {
        let one = told.containers.iter().find(|one| one.name == name).expect(name);
        let short = |path: &'a str| path.strip_prefix(dir).unwrap_or(path);
        let folders = one.folders.iter();
        folders
            .map(|folder| (short(&folder.path), folder.volume.as_deref(), folder.holds, folder.problem))
            .collect()
    }

    #[tokio::test]
    async fn what_docker_tells() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(store_in(dir.path()));
        let at = |name: &str| dir.path().join(name).to_string_lossy().into_owned();
        for folder in ["data/html", "data/config", "data/x1", "data/part", "away", "data/stack"] {
            std::fs::create_dir_all(at(folder)).unwrap();
        }
        std::fs::write(at("data/app.conf"), "x").unwrap();
        std::fs::write(at("data/stack/compose.yaml"), "x").unwrap();
        std::fs::write(at("data/stack/.env"), "x").unwrap();
        std::os::unix::fs::symlink(at("data/html"), at("data/link")).unwrap();
        let _socket = std::os::unix::net::UnixListener::bind(at("data/its.sock")).unwrap();
        let unnamed = "ab".repeat(32);
        let mut app = told(
            'a',
            "cloud-app-1",
            "docker.io/library/nginx:alpine",
            "cloud",
            &[
                ("volume", "cloud_html", &at("data/html"), "/usr/share/nginx/html", true),
                ("bind", "", &at("data/config"), "/etc/app", false),
                ("bind", "", &at("data/app.conf"), "/etc/app.conf", false),
                ("bind", "", &at("data/link"), "/linked", true),
                ("volume", &unnamed, &at("data/x1"), "/cache", true),
                ("bind", "", &at("away"), "/away", true),
                ("bind", "", &at("data/gone"), "/gone", true),
                ("bind", "", "/etc/localtime", "/etc/localtime", false),
                ("bind", "", "/", "/host", false),
                ("bind", "", "/proc/sys", "/host/sys", false),
                ("bind", "", &at("data/its.sock"), "/var/run/docker.sock", true),
                ("tmpfs", "", "", "/run", true),
                // A part of an image, which has a folder of the machine too.
                ("image", "", &at("data/part"), "/of-an-image", false),
            ],
        );
        app["Labels"]["com.docker.compose.project.working_dir"] = json!(at("data/stack"));
        app["Labels"]["com.docker.compose.project.config_files"] =
            json!(format!("{},/not/there.yaml", at("data/stack/compose.yaml")));
        let mut stopped = told('b', "Web", "ghcr.io/x/web:1@sha256:abc", "", &[]);
        stopped["State"] = json!("exited");
        // What no plan could name: a name that is none, no ID. And a name that others gave it.
        let bad = told('c', "../etc", "x", "", &[]);
        let linked = json!({"Id": id('d'), "Names": ["/web/db", "/old"], "Image": format!("sha256:{}", "e".repeat(64)), "Labels": null, "Mounts": null});
        // Podman's own, that holds a pod together.
        let pod = told('e', "517572a0a64e-infra", "localhost/podman-pause:5.4.2-1766335321", "", &[]);
        let list = json!([stopped, bad, linked, {"Names": ["/noid"]}, 7, app, pod]);
        let fake = Fake::start(dir.path(), "docker.sock", list);
        let look = containers(&store, dir.path(), &fake, Here::Machine).look().await;
        assert_eq!(look.runtimes["docker"].state, "ok");
        // Never asked: no socket was named.
        assert_eq!(look.runtimes["podman"].state, "unset");
        let named: Vec<_> = look
            .containers
            .iter()
            .map(|one| (one.name.as_str(), one.image.as_str(), one.state.as_str()))
            .collect();
        assert_eq!(
            named,
            [
                ("cloud-app-1", "nginx:alpine", "running"),
                ("old", "sha256:eeeeeeeeeeee", ""),
                ("Web", "ghcr.io/x/web:1", "exited"),
            ],
            "those of a project first, then by name"
        );
        assert_eq!(look.containers[0].project, "cloud");
        let base = format!("{}/", dir.path().display());
        assert_eq!(
            folders(&look, "cloud-app-1", &base),
            [
                ("data/x1", Some(""), Holds::Data, ""),
                ("data/html", Some("cloud_html"), Holds::Data, ""),
                ("away", None, Holds::Data, "outside"),
                ("data/config", None, Holds::Data, ""),
                ("data/app.conf", None, Holds::Data, ""),
                ("/etc/localtime", None, Holds::Machine, "outside"),
                ("data/gone", None, Holds::Data, "missing"),
                ("/", None, Holds::Machine, "outside"),
                ("/proc/sys", None, Holds::Machine, "outside"),
                ("data/its.sock", None, Holds::Machine, ""),
                ("data/stack/compose.yaml", None, Holds::Recipe, ""),
                ("data/stack/.env", None, Holds::Recipe, ""),
            ],
            "a link is what it leads to, once"
        );
        assert_eq!(
            fake.paths(),
            ["/containers/json?all=1", "/volumes"],
            "nothing more is asked where there is no database"
        );
    }

    /// A volume made with options of its own: a folder of the machine, which is what a plan backs up;
    /// a disk or a share, mounted only while a container that has it runs; memory, which is nowhere.
    #[tokio::test]
    async fn volumes_with_options() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(store_in(dir.path()));
        let disk = local_storage(&store, dir.path(), "disk").await;
        let at = |name: &str| dir.path().join("data").join(name).to_string_lossy().into_owned();
        let of = |name: &str| at(&format!("volumes/{name}/_data"));
        for name in ["plain", "bound", "odd", "disk", "memory", "plugin"] {
            std::fs::create_dir_all(of(name)).unwrap();
        }
        std::fs::create_dir_all(at("app")).unwrap();
        let names = ["plain", "bound", "odd", "disk", "memory", "plugin"];
        let sources: Vec<String> = names.iter().map(|name| of(name)).collect();
        let inside: Vec<String> = names.iter().map(|name| format!("/{name}")).collect();
        let mounts: Vec<_> = (0..names.len())
            .map(|n| ("volume", names[n], sources[n].as_str(), inside[n].as_str(), true))
            .collect();
        let volume = |name: &str, driver: &str, options: Value| json!({"Name": name, "Driver": driver, "Mountpoint": of(name), "Options": options, "Scope": "local"});
        let fake = Fake::start(dir.path(), "docker.sock", json!([told('a', "app", "nginx", "", &mounts)]));
        fake.set(|answers| {
            answers.volumes = json!([
                volume("plain", "local", Value::Null),
                volume("bound", "local", json!({"type": "none", "o": "rw,bind", "device": at("app")})),
                volume("odd", "local", json!({"type": "none", "o": "bind", "device": "app"})),
                volume("disk", "local", json!({"type": "ext4", "device": "/dev/sdz1"})),
                volume("memory", "local", json!({"type": "tmpfs", "device": "tmpfs", "o": "size=10m"})),
                volume("plugin", "rclone:latest", json!({})),
                {"Name": 7}, null
            ]);
        });
        let looker = containers(&store, dir.path(), &fake, Here::Machine);
        let base = format!("{}/data/", dir.path().display());
        let look = looker.look().await;
        assert_eq!(
            folders(&look, "app", &base),
            [
                ("app", Some("bound"), Holds::Data, ""),
                ("volumes/disk/_data", Some("disk"), Holds::Data, "away"),
                ("volumes/odd/_data", Some("odd"), Holds::Data, "away"),
                ("volumes/plain/_data", Some("plain"), Holds::Data, ""),
                ("volumes/plugin/_data", Some("plugin"), Holds::Data, "away"),
            ]
        );
        // Though a plan has the folder: there is nothing in it now.
        let plan = json!({"paths": [at("volumes"), at("app")], "containers": ["docker:app"], "excludes": [of("odd")]});
        let plan = plan_on(&store, dir.path(), &disk, "app", plan).await;
        let gaps = uncovered(&plan, &store.config(), &look);
        let gone = |name: &str| {
            format!(
                "app keeps data in {}, which is mounted only while it runs, and is not now",
                of(name)
            )
        };
        assert_eq!(gaps.iter().map(Gap::text).collect::<Vec<_>>(), [gone("disk"), gone("plugin")]);
        // While it runs they are there.
        let paths = crate::disks::tests::paths_in(dir.path());
        let line = |name: &str| format!("40 1 8:1 / {} rw - ext4 /dev/sdz1 rw\n", of(name));
        std::fs::write(&paths.mountinfo, [line("disk"), line("plugin")].concat()).unwrap();
        let look = looker.look().await;
        assert_eq!(uncovered(&plan, &store.config(), &look), []);
    }

    /// The tasks of a swarm: those of a service on its own are a project by its name, which stays when
    /// the names of its containers change; the stopped ones that came before are not told.
    #[tokio::test]
    async fn the_tasks_of_a_swarm() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(store_in(dir.path()));
        let task = |last: char, name: &str, service: &str, stack: &str, state: &str| {
            let mut one = told(last, name, "nginx", "", &[]);
            one["Labels"] = json!({"com.docker.swarm.task.id": name, "com.docker.swarm.service.name": service});
            if !stack.is_empty() {
                one["Labels"]["com.docker.stack.namespace"] = json!(stack);
            }
            one["State"] = json!(state);
            one
        };
        let list = json!([
            task('a', "web.1.old", "web", "", "exited"),
            task('b', "web.1.new", "web", "", "running"),
            task('c', "shop_app.1.old", "shop_app", "shop", "exited"),
            task('d', "shop_app.1.new", "shop_app", "shop", "running"),
            task('e', "job.1.done", "job", "", "exited"),
            told('f', "wiki", "wiki", "", &[]),
        ]);
        let fake = Fake::start(dir.path(), "docker.sock", list);
        let look = containers(&store, dir.path(), &fake, Here::Machine).look().await;
        let named: Vec<_> = look
            .containers
            .iter()
            .map(|one| (one.project.as_str(), one.name.as_str()))
            .collect();
        assert_eq!(
            named,
            [
                ("job", "job.1.done"),
                ("shop", "shop_app.1.new"),
                ("web", "web.1.new"),
                ("", "wiki"),
            ]
        );
    }

    /// Containers that keep something on a share whose server is off, seen from the machine and from a container that was
    /// given it: their folders are told as they are written, and nobody looks into one (the test fails then, at the end
    /// of Silence).
    #[tokio::test]
    async fn folders_on_a_share_that_does_not_answer() {
        for (here, own) in [(Here::Machine, None), (Here::Container(Some(id('f'))), Some("/srv"))] {
            let dir = tempfile::tempdir().unwrap();
            let top = std::fs::canonicalize(dir.path()).unwrap();
            let store = Arc::new(store_in(&top));
            let at = |name: &str| top.join(name).to_string_lossy().into_owned();
            std::fs::create_dir_all(at("data/nas/films")).unwrap();
            std::os::unix::fs::symlink(at("data/nas/films"), at("data/films")).unwrap();
            let mounted = format!(
                "1 0 8:1 / / rw - ext4 /dev/x rw\n2 1 0:40 / {} rw - nfs4 nas.lan:/x rw\n",
                at("data/nas")
            );
            std::fs::write(crate::disks::tests::paths_in(&top).mountinfo, mounted).unwrap();
            // What the machine has at /srv a container has in the folder data.
            let on = |name: &str| own.map_or_else(|| at(&format!("data/{name}")), |given| format!("{given}/{name}"));
            let keeps = [
                ("bind", "", on("nas/films"), "/films", true),
                ("bind", "", on("films"), "/linked", true),
            ];
            let keeps = keeps
                .each_ref()
                .map(|(kind, name, from, to, writes)| (*kind, *name, from.as_str(), *to, *writes));
            let mut jelly = told('a', "jelly", "jellyfin", "media", &keeps);
            jelly["Labels"]["com.docker.compose.project.working_dir"] = json!(on("nas/films"));
            let itself = told('f', "quickrest", "quickrest", "", &[("bind", "", "/srv", &at("data"), false)]);
            let fake = Fake::start(&top, "docker.sock", json!([jelly, itself]));
            let silence = crate::alive::tests::Silence::of(&top.join("data/nas"));
            let look = containers(&store, &top, &fake, here).look().await;
            drop(silence);
            let base = format!("{}/", top.display());
            let both = ["data/nas/films", "data/films"].map(|path| (path, None, Holds::Data, ""));
            assert_eq!(folders(&look, "jelly", &base), both, "{own:?}");
        }
    }

    /// Only what was made with compose has files it was made from.
    #[test]
    fn made_from_nothing() {
        let raw = Raw::read("docker", &told('a', "wiki", "wiki", "", &[])).unwrap();
        assert_eq!(raw.recipe, Vec::<String>::new());
        let mut own = told('a', "wiki", "wiki", "cloud", &[]);
        own["Labels"]["com.docker.compose.project.working_dir"] = json!("/srv/cloud");
        assert_eq!(Raw::read("docker", &own).unwrap().recipe, ["/srv/cloud/.env"]);
    }

    /// The kind of database that an image seems to be, with nothing told of where it keeps it.
    fn seems(image: &str, mounts: &[(&str, &str, &str, &str, bool)]) -> &'static str {
        Raw::read("docker", &told('a', "x", image, "", mounts)).unwrap().seems()
    }

    #[test]
    fn databases_by_their_image_and_by_what_they_keep() {
        for (image, kind) in [
            ("postgres:17-alpine", "postgresql"),
            ("docker.io/bitnami/postgresql:16", "postgresql"),
            ("ghcr.io/immich-app/postgres:14-vectorchord0.4.3-pgvectors0.2.0", "postgresql"),
            ("postgis/postgis:16-3.4", "postgresql"),
            ("pgvector/pgvector:pg17", "postgresql"),
            ("tensorchord/pgvecto-rs:pg14", "postgresql"),
            ("timescale/timescaledb-ha:pg16", "postgresql"),
            ("mariadb", "mariadb"),
            ("lscr.io/linuxserver/mariadb:latest", "mariadb"),
            ("localhost:5000/mysql:8.4", "mysql"),
            ("mysql/mysql-server", "mysql"),
            // They work with one, and are none.
            ("postgrest/postgrest", ""),
            ("prometheuscommunity/postgres-exporter", ""),
            ("prom/mysqld-exporter", ""),
            ("prodrigestivill/postgres-backup-local", ""),
            ("dpage/pgadmin4", ""),
            ("phpmyadmin:5", ""),
            ("supabase/postgres-meta", ""),
            ("nginx:mysql", ""),
            ("mysql.example.com/web:1", ""),
            ("redis:alpine", ""),
        ] {
            assert_eq!(seems(image, &[]), kind, "{image}");
        }
        let keeps = |at, writes| [("volume", "v", "/v", at, writes)];
        assert_eq!(seems("mine/db", &keeps("/var/lib/postgresql/data", true)), "postgresql");
        assert_eq!(seems("mine/db", &keeps("/var/lib/mysql", true)), "mysql");
        // One that reads the files of another, or works with them.
        assert_eq!(seems("mine/look", &keeps("/var/lib/mysql", false)), "");
        assert_eq!(seems("x/mysql-backup", &keeps("/var/lib/mysql", true)), "");
    }

    #[tokio::test]
    async fn what_a_database_was_given() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(store_in(dir.path()));
        let at = |name: &str| dir.path().join("data").join(name).to_string_lossy().into_owned();
        for folder in ["pg", "init", "my", "conf"] {
            std::fs::create_dir_all(at(folder)).unwrap();
        }
        let list = json!([
            told(
                'a',
                "pg",
                "postgres:17",
                "",
                &[
                    ("volume", "pg", &at("pg"), "/var/lib/postgresql/data", true),
                    ("bind", "", &at("init"), "/docker-entrypoint-initdb.d", true),
                ]
            ),
            told(
                'b',
                "my",
                "mine/db",
                "",
                &[("volume", "my", &at("my"), "/var/lib/mysql", true)]
            ),
            told(
                'c',
                "conf",
                "lscr.io/linuxserver/mariadb",
                "",
                &[("bind", "", &at("conf"), "/config", true)]
            ),
            told('d', "bare", "postgres", "", &[]),
        ]);
        let fake = Fake::start(dir.path(), "docker.sock", list);
        let given = |env: &[&str]| json!({"Config": {"Env": env}});
        fake.set(|answers| {
            answers.whole.insert(
                id('a'),
                given(&[
                    "POSTGRES_USER=cloud",
                    "POSTGRES_PASSWORD=pw-one",
                    "PGDATA=/var/lib/postgresql/data",
                    "PG_MAJOR=17",
                ]),
            );
            answers.whole.insert(
                id('b'),
                given(&[
                    "MARIADB_ROOT_PASSWORD=pw-two",
                    "MARIADB_VERSION=1:11.8",
                    "MYSQL_ROOT_PASSWORD=",
                ]),
            );
            answers
                .whole
                .insert(id('c'), given(&["MARIADB_ROOT_PASSWORD=", "MYSQL_ROOT_PASSWORD=pw-three"]));
        });
        let look = containers(&store, dir.path(), &fake, Here::Machine).look().await;
        let of = |name: &str| {
            look.containers
                .iter()
                .find(|one| one.name == name)
                .unwrap()
                .database
                .clone()
                .unwrap()
        };
        let database = |kind, user: &str, password: &str| Database {
            kind,
            user: user.into(),
            password: password.into(),
        };
        assert_eq!(of("pg"), database("postgresql", "cloud", ""));
        assert_eq!(of("my"), database("mariadb", "root", "MARIADB_ROOT_PASSWORD"));
        assert_eq!(of("conf"), database("mariadb", "root", "MYSQL_ROOT_PASSWORD"));
        // Nothing was told of it: what its image is made to be.
        assert_eq!(of("bare"), database("postgresql", "postgres", ""));
        let base = format!("{}/data/", dir.path().display());
        assert_eq!(
            folders(&look, "pg", &base),
            [("pg", Some("pg"), Holds::Database, ""), ("init", None, Holds::Data, "")]
        );
        assert_eq!(
            folders(&look, "conf", &base),
            [("conf", None, Holds::Database, "")],
            "all it may write"
        );
        let whole = document(&look, &store.config()).to_string();
        assert!(!whole.contains("pw-"), "no password is told: {whole}");
        // Some that Docker has nothing to say of, however long one waits, hold the others up once.
        fake.set(|answers| answers.stuck = ['b', 'c', 'd'].map(id).to_vec());
        let begun = std::time::Instant::now();
        let look = containers(&store, dir.path(), &fake, Here::Machine).look().await;
        assert!(begun.elapsed() < LOOK_TIME, "{:?}", begun.elapsed());
        let told: Vec<_> = look
            .containers
            .iter()
            .map(|one| (one.name.as_str(), one.database.as_ref().unwrap().user.as_str()))
            .collect();
        assert_eq!(
            told,
            [("bare", "postgres"), ("conf", "root"), ("my", "root"), ("pg", "cloud")]
        );
    }

    #[test]
    fn sockets_of_the_environment() {
        let read = |pairs: &[(&str, &str)]| {
            let env: Env = pairs
                .iter()
                .map(|(name, value)| ((*name).to_string(), (*value).to_string()))
                .collect();
            Sockets::from_env(&env)
        };
        let usual = read(&[("DOCKER_SOCKET", " ")]).unwrap();
        assert_eq!(usual.path("docker"), Some(Path::new("/var/run/docker.sock")));
        assert_eq!(usual.path("podman"), Some(Path::new("/run/podman/podman.sock")));
        assert!(!usual.given("docker") && !usual.no_stop);
        for (word, no_stop) in [("false", true), ("true", false), ("flase", true), ("0", true)] {
            assert_eq!(read(&[("STOP_CONTAINERS", word)]).unwrap().no_stop, no_stop, "{word}");
        }
        let named = read(&[
            ("DOCKER_SOCKET", "unix:///run/user/1000/docker.sock"),
            ("PODMAN_SOCKET", "none"),
        ])
        .unwrap();
        assert_eq!(named.path("docker"), Some(Path::new("/run/user/1000/docker.sock")));
        assert!(named.given("docker"));
        assert_eq!((named.path("podman"), named.given("podman")), (None, false));
        // A socket is there while its file is, and answers while somebody listens.
        let dir = tempfile::tempdir().unwrap();
        let at = dir.path().join("p.sock");
        let podman = Sockets::of(&[("podman", &at)]);
        assert!(podman.there("podman").is_none() && !podman.answers("podman"));
        let listens = std::os::unix::net::UnixListener::bind(&at).unwrap();
        assert!(podman.there("podman").is_some() && podman.answers("podman"));
        drop(listens);
        assert!(podman.there("podman").is_some() && !podman.answers("podman"));
        std::fs::remove_file(&at).unwrap();
        std::fs::write(&at, "a file").unwrap();
        assert!(podman.there("podman").is_none(), "a file is no socket");
        for wrong in ["tcp://127.0.0.1:2375", "docker.sock", "/run/"] {
            let said = read(&[("DOCKER_SOCKET", wrong)]).unwrap_err();
            assert!(
                said.starts_with("DOCKER_SOCKET must be the absolute path") && said.ends_with(wrong),
                "{said}"
            );
        }
    }

    #[tokio::test]
    async fn a_daemon_that_tells_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let state = |sockets: Sockets, docker: &str| {
            let store = Arc::new(store_in(&tempfile::tempdir_in(dir.path()).unwrap().keep()));
            store.set_sockets(sockets);
            store.set_dump_programs(crate::dbdump::Programs {
                docker: docker.into(),
                ..Default::default()
            });
            let disks = Watch::new(crate::disks::tests::paths_in(dir.path()));
            let looker = Containers::new(store, Arc::new(disks), Here::Machine);
            async move { looker.look().await }
        };
        let none = dir.path().join("none.sock");
        let docker = |path: &Path| Sockets::of(&[("docker", path)]);
        assert_eq!(state(docker(&none), "").await.runtimes["docker"].state, "none");
        // Docker is here, and does not run: with its socket gone, or left behind.
        assert_eq!(state(docker(&none), "/usr/bin/docker").await.runtimes["docker"].state, "off");
        let left = dir.path().join("left.sock");
        drop(std::os::unix::net::UnixListener::bind(&left).unwrap());
        assert_eq!(state(docker(&left), "").await.runtimes["docker"].state, "off");
        let fake = Fake::start(dir.path(), "docker.sock", json!({"message": "no list"}));
        let silent = |text: &str| Runtime {
            state: "silent",
            text: text.into(),
        };
        assert_eq!(state(docker(&fake.socket), "").await.runtimes["docker"], silent("no list"));
        fake.set(|answers| answers.refuses = Some(403));
        assert_eq!(state(docker(&fake.socket), "").await.runtimes["docker"], silent("not today"));
        fake.set(|answers| answers.slow = true);
        let slow = state(docker(&fake.socket), "").await;
        assert_eq!(slow.runtimes["docker"], silent("it did not answer in 2 seconds"));
        // Podman under Docker's name too: its containers are told once.
        fake.set(|answers| {
            answers.slow = false;
            answers.refuses = None;
            answers.list = json!([told('a', "one", "x", "", &[])]);
        });
        let link = dir.path().join("as-docker.sock");
        std::os::unix::fs::symlink(&fake.socket, &link).unwrap();
        let both = state(Sockets::of(&[("docker", &link), ("podman", &fake.socket)]), "").await;
        assert_eq!((both.runtimes["docker"].state, both.runtimes["podman"].state), ("none", "ok"));
        let names: Vec<_> = both.containers.iter().map(|one| (one.runtime, one.name.as_str())).collect();
        assert_eq!(names, [("podman", "one")]);
    }

    /// Two lines of the mountinfo of a container, as Docker and as Podman make it.
    #[test]
    fn the_container_this_one_is() {
        let docker = format!(
            "1549 1542 0:55 / / ro - overlay overlay rw\n1551 1542 254:2 /var/lib/docker/containers/{}/hostname /etc/hostname ro,relatime - ext4 /dev/vda2 rw\n",
            id('a')
        );
        let podman = format!(
            "1713 1705 0:25 /containers/storage/overlay-containers/{}/userdata/hosts /etc/hosts rw,relatime - tmpfs tmpfs rw\n",
            id('b')
        );
        let elsewhere = format!(
            "1 2 254:2 /{}/data /data rw - ext4 /dev/vda2 rw\n1 2 254:2 /etc/hosts /etc/hosts rw - ext4 /dev/vda2 rw\n",
            id('c')
        );
        assert_eq!(own_id(&docker), Some(id('a')));
        assert_eq!(own_id(&podman), Some(id('b')));
        assert_eq!(own_id(&elsewhere), None);
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(Here::look(dir.path(), &docker), Here::Machine);
        std::fs::write(dir.path().join(".dockerenv"), "").unwrap();
        assert_eq!(Here::look(dir.path(), &docker), Here::Container(Some(id('a'))));
        assert_eq!(Here::look(dir.path(), &elsewhere), Here::Container(None));
    }

    /// In a container, QuickRest sees of the others what it was given, where it was given it.
    #[tokio::test]
    async fn seen_from_a_container() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(store_in(dir.path()));
        let at = |name: &str| dir.path().join("data").join(name).to_string_lossy().into_owned();
        std::fs::create_dir_all(at("volumes/html/_data")).unwrap();
        std::fs::create_dir_all(at("srv/app/data")).unwrap();
        std::fs::create_dir_all(at("near")).unwrap();
        std::fs::write(at("srv/app/compose.yaml"), "x").unwrap();
        let mut app = told(
            'a',
            "app",
            "nginx",
            "app",
            &[
                ("volume", "html", "/var/lib/docker/volumes/html/_data", "/html", true),
                ("bind", "", "/srv/app/data", "/data", true),
                ("bind", "", "/mnt/photos", "/photos", true),
                ("bind", "", "/srvs", "/srvs", true),
            ],
        );
        app["Labels"]["com.docker.compose.project.config_files"] = json!("/srv/app/compose.yaml");
        let own = told(
            'f',
            "quickrest",
            "quickrest",
            "",
            &[
                ("bind", "", "/var/lib/docker/volumes", &at("volumes"), false),
                ("bind", "", "/srv", &at("srv"), false),
                ("bind", "", "/", "/nowhere", false),
                ("bind", "", "/srv/app/data", &at("near"), false),
            ],
        );
        // The whole disk was not given, or everything would be there.
        let own = {
            let mut own = own;
            own["Mounts"].as_array_mut().unwrap().remove(2);
            own
        };
        let fake = Fake::start(dir.path(), "docker.sock", json!([app, own]));
        let base = format!("{}/data/", dir.path().display());
        let looker = containers(&store, dir.path(), &fake, Here::Container(Some(id('f'))));
        let look = looker.look().await;
        assert_eq!(look.containers.len(), 1, "not itself");
        assert_eq!(
            folders(&look, "app", &base),
            [
                ("volumes/html/_data", Some("html"), Holds::Data, ""),
                ("near", None, Holds::Data, ""),
                ("/mnt/photos", None, Holds::Data, "unseen"),
                ("/srvs", None, Holds::Data, "unseen"),
                ("srv/app/compose.yaml", None, Holds::Recipe, ""),
            ]
        );
        // One that cannot tell which it is sees nothing for sure.
        let lost = Containers::new(Arc::clone(&store), Arc::clone(&looker.disks), Here::Container(None));
        let look = lost.look().await;
        assert_eq!(look.containers.len(), 2);
        assert!(
            look.containers
                .iter()
                .flat_map(|one| &one.folders)
                .all(|folder| folder.problem == "unseen")
        );
    }

    /// A folder on a share, or that waits to be mounted, is told by its path: looking into it would
    /// wait for a server that is off. This one is not even there, and nobody finds out.
    #[tokio::test]
    async fn a_folder_on_a_share_is_not_looked_into() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(store_in(dir.path()));
        let at = |name: &str| dir.path().join("data").join(name).to_string_lossy().into_owned();
        let mounts = [
            ("bind", "", &*at("nas/films"), "/films", true),
            ("bind", "", &*at("gone"), "/gone", true),
        ];
        let fake = Fake::start(dir.path(), "docker.sock", json!([told('a', "app", "nginx", "", &mounts)]));
        let looker = containers(&store, dir.path(), &fake, Here::Machine);
        let paths = crate::disks::tests::paths_in(dir.path());
        let line = format!("40 1 0:40 / {} rw - nfs4 nas.example.com:/films rw\n", at("nas"));
        std::fs::write(&paths.mountinfo, line).unwrap();
        let look = looker.look().await;
        let base = format!("{}/data/", dir.path().display());
        assert_eq!(
            folders(&look, "app", &base),
            [("nas/films", None, Holds::Data, ""), ("gone", None, Holds::Data, "missing"),]
        );
    }

    /// What a container keeps behind a link of a plan's folder is not in its backups: restic saves
    /// the link. It is told where it is, and so are the folders that a plan names through one.
    #[tokio::test]
    async fn a_folder_behind_a_link_is_told_where_it_is() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(store_in(dir.path()));
        let disk = local_storage(&store, dir.path(), "disk").await;
        let base = std::fs::canonicalize(dir.path().join("data")).unwrap();
        let at = |name: &str| base.join(name).to_string_lossy().into_owned();
        std::fs::create_dir_all(at("disk/apps/shop/html")).unwrap();
        std::fs::create_dir_all(at("home")).unwrap();
        std::os::unix::fs::symlink(at("disk/apps"), at("home/apps")).unwrap();
        // As docker compose tells it, started from a folder reached through the link.
        let html = at("home/apps/shop/html");
        let list = json!([told('a', "shop", "nginx", "", &[("bind", "", &html, "/html", true)])]);
        let fake = Fake::start(dir.path(), "docker.sock", list);
        let looker = containers(&store, dir.path(), &fake, Here::Machine);
        let real = at("disk/apps/shop/html");
        for (n, (paths, excludes, covered)) in [
            (json!([at("home")]), json!([]), false),
            (json!([at("home/apps")]), json!([]), false),
            (json!([at("disk")]), json!([]), true),
            (json!([html]), json!([]), true),
            (json!([at("home/apps/shop")]), json!([]), true),
            (json!([at("home"), real]), json!([]), true),
            // Left out as the plan names it, or as it is told.
            (json!([at("home/apps/shop")]), json!([html]), false),
            (json!([at("disk")]), json!([real]), false),
        ]
        .into_iter()
        .enumerate()
        {
            let document =
                json!({"name": format!("P{n}"), "paths": paths, "excludes": excludes, "containers": ["docker:shop"]});
            let plan = plan_on(&store, dir.path(), &disk, &format!("p{n}"), document).await;
            let told = document_of(&looker, &store).await;
            let folder = &told["containers"][0]["folders"][0];
            assert_eq!(folder["path"], real);
            assert_eq!(folder["plans"], if covered { json!([plan.id]) } else { json!([]) }, "{paths}");
            // What is left out by name is not told again.
            let gaps = told["uncovered"][&plan.id].as_array().unwrap().len();
            assert_eq!(gaps, usize::from(!covered && excludes == json!([])), "{paths} {excludes}");
            store.delete_plan(&plan.id).await.unwrap();
        }
    }

    /// In a container a link in a folder it was given leads to where the machine has it: that may be
    /// in another folder it was given, or in none.
    #[tokio::test]
    async fn a_link_seen_from_a_container() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(store_in(dir.path()));
        let disk = local_storage(&store, dir.path(), "disk").await;
        let at = |name: &str| dir.path().join("data").join(name).to_string_lossy().into_owned();
        std::fs::create_dir_all(at("apps")).unwrap();
        std::fs::create_dir_all(at("more/wiki/html")).unwrap();
        for (to, link) in [
            ("/machine/disk", "apps/away"),
            ("/machine/more/wiki", "apps/wiki"),
            ("gone", "apps/broken"),
        ] {
            std::os::unix::fs::symlink(to, at(link)).unwrap();
        }
        let own = told(
            'a',
            "quickrest",
            "quickrest",
            "",
            &[
                ("bind", "", "/machine/apps", &at("apps"), false),
                ("bind", "", "/machine/more", &at("more"), false),
            ],
        );
        let app = told(
            'b',
            "app",
            "nginx",
            "",
            &[
                ("bind", "", "/machine/apps/away/films", "/films", true),
                ("bind", "", "/machine/apps/wiki/html", "/html", true),
                ("bind", "", "/machine/apps/broken", "/broken", true),
            ],
        );
        let fake = Fake::start(dir.path(), "docker.sock", json!([own, app]));
        let looker = containers(&store, dir.path(), &fake, Here::Container(Some(id('a'))));
        let look = looker.look().await;
        let base = format!("{}/data/", dir.path().display());
        assert_eq!(
            folders(&look, "app", &base),
            [
                ("apps/broken", None, Holds::Data, "missing"),
                ("/machine/disk/films", None, Holds::Data, "unseen"),
                ("more/wiki/html", None, Holds::Data, ""),
            ]
        );
        let plan = json!({"paths": [at("apps"), at("more")], "containers": ["docker:app"]});
        let plan = plan_on(&store, dir.path(), &disk, "app", plan).await;
        let gaps: Vec<String> = uncovered(&plan, &store.config(), &look).iter().map(Gap::text).collect();
        assert_eq!(gaps, ["app keeps data in /machine/disk/films, and no plan backs it up"]);
    }

    /// A plan that stays on one filesystem gets to a folder on another one only from there.
    #[tokio::test]
    async fn a_folder_on_another_disk_is_one_of_its_own() {
        let dir = tempfile::tempdir().unwrap();
        let store = store_in(dir.path());
        let disk = local_storage(&store, dir.path(), "disk").await;
        let at = |name: &str| dir.path().join("data").join(name).to_string_lossy().into_owned();
        let folder = Folder {
            path: at("disk/films"),
            filesystem: at("disk"),
            volume: None,
            inside: "/films".into(),
            holds: Holds::Data,
            writes: true,
            problem: "",
        };
        let told = Told {
            inside: false,
            own: Own::None,
            runtimes: BTreeMap::new(),
            containers: Vec::new(),
            leads: BTreeMap::new(),
        };
        let data = dir.path().join("data").to_string_lossy().into_owned();
        for (n, (paths, one, whole)) in [
            (vec![data.clone()], false, true),
            (vec![at("disk")], true, true),
            (vec![at("disk/films")], true, true),
            (vec![data.clone(), at("disk")], true, true),
            (vec![at("disk/films/new")], false, false),
        ]
        .into_iter()
        .enumerate()
        {
            for stays in [false, true] {
                let document = json!({"name": format!("P{n}{stays}"), "paths": paths, "one_file_system": stays});
                let plan = plan_on(&store, dir.path(), &disk, &format!("p{n}{stays}"), document).await;
                let has = if stays { one } else { whole };
                assert_eq!(backs_up(&plan, &folder, &told), has, "{paths:?}, on one: {stays}");
            }
        }
    }

    #[test]
    fn who_a_plan_names() {
        for (named, is) in [
            ("docker:wiki", true),
            ("docker:cloud/*", true),
            ("podman:wiki", false),
            ("podman:cloud/*", false),
            ("docker:cloud", false),
            ("docker:wiki/*", false),
            ("wiki", false),
        ] {
            assert_eq!(is_named(named, "docker", "wiki", "cloud"), is, "{named}");
        }
        assert!(!is_named("docker:/*", "docker", "wiki", "cloud"));
    }

    #[test]
    fn patterns_that_are_one_path() {
        for (pattern, path) in [
            ("/srv/media", Some("/srv/media")),
            ("/srv/media/", Some("/srv/media")),
            (r"/srv/a\*b\[c\\", Some(r"/srv/a*b[c\")),
            ("/srv/*", None),
            ("/srv/a?", None),
            ("/srv/[ab]", None),
            ("media", None),
            ("**/media", None),
            ("!/srv/media", None),
        ] {
            assert_eq!(exact_path(pattern).as_deref(), path, "{pattern}");
        }
        for path in ["/srv/media", r"/srv/a*b[c\?", "/srv/è un nome"] {
            assert_eq!(exact_path(&pattern_of(path)).as_deref(), Some(path));
        }
    }

    #[tokio::test]
    async fn what_no_plan_backs_up() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(store_in(dir.path()));
        let disk = local_storage(&store, dir.path(), "disk").await;
        let at = |name: &str| dir.path().join("data").join(name).to_string_lossy().into_owned();
        for folder in ["html", "config", "new", "media", "db", "wiki"] {
            std::fs::create_dir_all(at(folder)).unwrap();
        }
        let app = |mounts: &[(&str, &str, &str, &str, bool)]| told('a', "cloud-app-1", "nginx", "cloud", mounts);
        let html = at("html");
        let list = |more: &[(&str, &str, &str, &str, bool)]| {
            let mounts = [&[("volume", "html", html.as_str(), "/html", true)][..], more].concat();
            json!([
                app(&mounts),
                told(
                    'b',
                    "cloud-db-1",
                    "postgres",
                    "cloud",
                    &[("volume", "db", &at("db"), "/var/lib/postgresql/data", true)]
                ),
                told('c', "wiki", "wiki", "", &[("volume", "wiki", &at("wiki"), "/wiki", true)]),
            ])
        };
        let fake = Fake::start(dir.path(), "docker.sock", list(&[]));
        let looker = containers(&store, dir.path(), &fake, Here::Machine);
        let plan = plan_on(
            &store,
            dir.path(),
            &disk,
            "cloud",
            json!({"paths": [html], "containers": ["docker:cloud/*", "docker:cloud/*"]}),
        )
        .await;
        assert_eq!(plan.containers, ["docker:cloud/*"], "none twice");
        let gaps = async || {
            let config = store.config();
            let gaps = uncovered(config.plan(&plan.id).unwrap(), &config, &looker.look().await);
            gaps.iter().map(Gap::text).collect::<Vec<_>>()
        };
        let no_dump = "cloud-db-1 runs a database (PostgreSQL), and no plan makes its dump";
        assert_eq!(gaps().await, [no_dump], "what is not of the project is nobody's matter");
        // Another plan makes it.
        let dump = json!({"name": "Dump", "database": {"kind": "postgresql", "runtime": "docker", "container": "cloud-db-1"}});
        let mut dump = plan_on(&store, dir.path(), &disk, "dump", dump).await;
        assert_eq!(gaps().await, Vec::<String>::new());
        // By the ID that docker ps shows, too; not by some letters of it.
        for (named, left) in [
            (id('b')[..12].to_string(), 0),
            (id('b')[..4].to_string(), 1),
            ("other".into(), 1),
        ] {
            let mut document = json!(dump);
            document["database"]["container"] = json!(named);
            dump = store.save_plan(Some(&dump.id), &document).await.unwrap();
            assert_eq!(gaps().await.len(), left, "{named}");
        }
        let mut document = json!(dump);
        document["database"]["container"] = json!("cloud-db-1");
        store.save_plan(Some(&dump.id), &document).await.unwrap();
        assert!(dump.containers.is_empty());
        // Something it keeps since, in and out of the roots; what is of the machine is not told.
        let away = dir.path().join("away").to_string_lossy().into_owned();
        std::fs::create_dir_all(&away).unwrap();
        let more = [
            ("bind", "", &*at("new"), "/new", true),
            ("bind", "", &*at("media"), "/media", false),
            ("bind", "", &*away, "/away", true),
            ("bind", "", "/var/run/docker.sock", "/var/run/docker.sock", true),
            ("bind", "", &*at("never"), "/never", true),
        ];
        fake.set(|answers| answers.list = list(&more));
        let keeps = |path: &str| format!("cloud-app-1 keeps data in {path}, and no plan backs it up");
        assert_eq!(gaps().await, [keeps(&away), keeps(&at("media")), keeps(&at("new"))]);
        // Left out by name, or backed up by another plan: known.
        let mut document = json!(store.config().plan(&plan.id).unwrap());
        document["excludes"] = json!([at("media"), away, "*.tmp"]);
        store.save_plan(Some(&plan.id), &document).await.unwrap();
        assert_eq!(gaps().await, [keeps(&at("new"))]);
        // One that has the folder over it, and leaves it out, does not.
        let around = json!({"name": "Around", "paths": [dir.path().join("data")], "excludes": [at("new")]});
        let around = plan_on(&store, dir.path(), &disk, "around", around).await;
        assert_eq!(gaps().await, [keeps(&at("new"))]);
        store.delete_plan(&around.id).await.unwrap();
        let other = plan_on(
            &store,
            dir.path(),
            &disk,
            "other",
            json!({"name": "Other", "paths": [at("new")]}),
        )
        .await;
        assert_eq!(gaps().await, Vec::<String>::new());
        // What the page is told: who backs up what, and what is left of each plan made for some.
        let told = document_of(&looker, &store).await;
        let folder = |path: &str| {
            let app = &told["containers"][0]["folders"];
            app.as_array().unwrap().iter().find(|one| one["path"] == *path).unwrap()["plans"].clone()
        };
        assert_eq!(folder(&html), json!([plan.id]));
        assert_eq!(folder(&at("new")), json!([other.id]));
        assert_eq!(folder(&at("media")), json!([]));
        assert_eq!(told["containers"][1]["database"]["plans"], json!([dump.id]));
        assert_eq!(told["uncovered"], json!({plan.id.clone(): []}));
        // The files of the database are enough too, where one wants them.
        store.delete_plan(&dump.id).await.unwrap();
        assert_eq!(gaps().await, [no_dump]);
        let files = plan_on(
            &store,
            dir.path(),
            &disk,
            "files",
            json!({"name": "Files", "paths": [at("db")]}),
        )
        .await;
        assert_eq!(gaps().await, Vec::<String>::new());
        store.delete_plan(&files.id).await.unwrap();
        document["excludes"] = json!([at("media"), away, at("db")]);
        store.save_plan(Some(&plan.id), &document).await.unwrap();
        assert_eq!(gaps().await, Vec::<String>::new(), "left out by name");
        // Gone, and nobody to ask.
        fake.set(|answers| answers.list = json!([]));
        assert_eq!(gaps().await, ["Docker has no container of cloud any more"]);
        fake.set(|answers| answers.refuses = Some(500));
        document["containers"] = json!(["docker:cloud/*", "docker:wiki"]);
        store.save_plan(Some(&plan.id), &document).await.unwrap();
        assert_eq!(gaps().await, ["Docker did not tell its containers: not today"], "said once");
        document["containers"] = json!(["podman:wiki"]);
        store.save_plan(Some(&plan.id), &document).await.unwrap();
        assert_eq!(gaps().await, ["Podman did not tell its containers: root wants it not asked"]);
    }

    /// What the page is told.
    async fn document_of(looker: &Containers, store: &Store) -> Value {
        document(&looker.look().await, &store.config())
    }
}
