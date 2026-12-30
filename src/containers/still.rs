//! Has a container stand still while its files are read, or written over by a restore in place: stopped
//! or paused, and started again after.
//!
//! This is all of what is asked of a daemon that changes the machine. Which containers it is done to
//! says a plan (writers, in mod.rs), when says the engine (engine/still.rs), and only one that was
//! stopped here is started here.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use hyper::Method;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::daemon::{ask, ask_within, refusal};
use super::{Container, ID, NAMED};

/// How long one is given to end by itself before it is killed, when it does not say so (docker stop).
const GRACE: u64 = 10;
/// The longest that one is given: some say that they want to be waited for without end.
const LONGEST_GRACE: u64 = 600;
/// How long a daemon may take to have one go on.
const DONE_TIME: Duration = Duration::from_secs(if cfg!(test) { 2 } else { 60 });
/// How long it may take to stop one, besides the time that this is given, or to pause it. What was asked for is done,
/// whoever waits for it: once nobody waits any more it leaves a container down, that nobody starts again.
const STILL_TIME: Duration = Duration::from_secs(if cfg!(test) { 6 } else { 600 });
/// How long one that says how it is may take to be well once started, and how often it is asked.
const WELL_TIME: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 60 });
const WELL_POLL: Duration = Duration::from_millis(if cfg!(test) { 20 } else { 1000 });

// ---------------------------
//   Standing
// ---------------------------
/// A container that QuickRest made stand still, as history.db keeps it until it goes on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Standing {
    /// One of RUNTIMES.
    pub runtime: String,
    /// Its ID.
    pub id: String,
    /// Its name, by which it is found again when it was made anew meanwhile.
    pub name: String,
    /// Whether it is paused; else it is stopped.
    pub paused: bool,
    /// How many of the others are to run before it does, one after the other (ranks).
    pub rank: usize,
    /// Since when, in seconds.
    pub since: i64,
}

// ---------------------------
//   Standing impl
// ---------------------------
impl Standing {
    /// One that is to stand still from now on.
    pub fn new(one: &Container, paused: bool, rank: usize, since: i64) -> Self {
        Self {
            runtime: one.runtime.to_string(),
            id: one.id.clone(),
            name: one.name.clone(),
            paused,
            rank,
            since,
        }
    }

    /// Whether it can be asked for: both go into the path of a request.
    pub fn is_sound(&self) -> bool {
        ID.is_match(&self.id) && NAMED.is_match(&self.name)
    }

    /// What tells it from the others of the machine.
    pub fn key(&self) -> (String, String) {
        (self.runtime.clone(), self.id.clone())
    }
}

// ---------------------------
//   Now
// ---------------------------
/// How a container is, as its daemon tells it of this one alone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Now {
    /// Its ID.
    id: String,
    /// Whether it runs, paused or not.
    pub runs: bool,
    /// Whether it is paused.
    pub paused: bool,
    /// How it says it is (starting, healthy, unhealthy), "" when it says nothing of it.
    health: String,
    /// Whether its daemon removes it when it stops (--rm), with the volumes that have no name.
    pub is_removed: bool,
    /// How many seconds it is given to end by itself.
    grace: u64,
    /// The code that it ended with, when it does not run.
    code: i64,
    /// The container whose network it uses, "" for none.
    pub network: String,
}

// ---------------------------
//   Now impl
// ---------------------------
impl Now {
    /// Ask the daemon at socket for one, by its ID or its name; None when there is no such container.
    pub async fn of(socket: &Path, named: &str) -> Result<Option<Self>, String> {
        let path = format!("/containers/{named}/json");
        let (status, told) = ask(socket, Method::GET, &path, None).await.map_err(|err| err.text())?;
        match status {
            200 => Ok(Some(Self::read(&told))),
            404 => Ok(None),
            _ => Err(refusal(status, &told)),
        }
    }

    /// Read what it told.
    fn read(told: &Value) -> Self {
        let (state, given) = (&told["State"], &told["Config"]["StopTimeout"]);
        let is = |value: &Value| value.as_bool() == Some(true);
        Self {
            id: told["Id"].as_str().unwrap_or_default().to_string(),
            runs: is(&state["Running"]) || is(&state["Restarting"]) || is(&state["Paused"]),
            paused: is(&state["Paused"]),
            health: state["Health"]["Status"].as_str().unwrap_or_default().to_lowercase(),
            is_removed: is(&told["HostConfig"]["AutoRemove"]),
            // Below zero: for ever.
            grace: given.as_i64().map_or(GRACE, |seconds| {
                u64::try_from(seconds).map_or(LONGEST_GRACE, |seconds| seconds.min(LONGEST_GRACE))
            }),
            code: state["ExitCode"].as_i64().unwrap_or(0),
            network: network_of(told["HostConfig"]["NetworkMode"].as_str().unwrap_or_default()),
        }
    }

    /// The code that it ended with, when it does not run and did not end well: one that had done its work has 0.
    pub fn failed(&self) -> Option<i64> {
        Some(self.code).filter(|code| !self.runs && *code != 0)
    }

    /// Whether nothing more is to be waited for: it says that it is well, or that it is not, or nothing at all.
    fn has_settled(&self) -> bool {
        !self.runs || self.health != "starting"
    }
}

// ---------------------------
//   network_of
// ---------------------------
/// The container whose network another one uses, from the mode of its network ("container:ID"); "" for any other.
pub fn network_of(mode: &str) -> String {
    mode.strip_prefix("container:").unwrap_or_default().to_string()
}

// ---------------------------
//   Went
// ---------------------------
/// What came of one that was to go on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Went {
    /// It runs again.
    On,
    /// It ran already: somebody else started it.
    Before,
    /// There is no such container any more; or it was paused and has ended, as when the machine was turned
    /// off, and its daemon starts it or not as it does with the others.
    Gone,
}

// ---------------------------
//   done
// ---------------------------
/// Have the daemon at socket do something, for as long as limit: why it did not.
async fn done(socket: &Path, path: &str, limit: Duration) -> Result<(), String> {
    let asked = ask_within(limit, socket, Method::POST, path, None).await;
    let (status, said) = asked.map_err(|err| err.text())?;
    // 304: it was so already.
    if status < 300 || status == 304 {
        Ok(())
    } else {
        Err(refusal(status, &said))
    }
}

/// Stop a container, or pause it, that was found to be so. It is given the time that it says to end by
/// itself: to stop waiting before would leave it to end later, when nobody starts it again.
pub async fn stand_still(socket: &Path, one: &Standing, now: &Now) -> Result<(), String> {
    let id = &one.id;
    if one.paused {
        return done(socket, &format!("/containers/{id}/pause"), STILL_TIME).await;
    }
    let grace = now.grace;
    let limit = Duration::from_secs(grace) + STILL_TIME;
    done(socket, &format!("/containers/{id}/stop?t={grace}"), limit).await
}

/// Have a container go on that stood still.
pub async fn go_on(socket: &Path, one: &Standing) -> Result<Went, String> {
    // One made anew meanwhile, by an update for example, has another ID and the same name.
    let found = match Now::of(socket, &one.id).await? {
        Some(now) => Some(now),
        None => Now::of(socket, &one.name).await?,
    };
    let Some(now) = found.filter(|now| ID.is_match(&now.id)) else {
        return Ok(Went::Gone);
    };
    let what = match (now.runs, now.paused) {
        (true, true) => "unpause",
        (true, false) => return Ok(Went::Before),
        (false, _) if one.paused => return Ok(Went::Gone),
        (false, _) => "start",
    };
    done(socket, &format!("/containers/{}/{what}", now.id), DONE_TIME).await?;
    Ok(Went::On)
}

/// Wait for a container that was started to say that it is well, or that it is not, when it says so at all:
/// others are started after it that need it. Not for longer than WELL_TIME.
pub async fn settled(socket: &Path, id: &str) {
    let asked = async {
        while let Ok(Some(now)) = Now::of(socket, id).await {
            if now.has_settled() {
                return;
            }
            tokio::time::sleep(WELL_POLL).await;
        }
    };
    let _ = tokio::time::timeout(WELL_TIME, asked).await;
}

// ---------------------------
//   ranks
// ---------------------------
/// How many of these containers are to run before each of them does, one after the other: by the network it
/// uses and by what docker compose was told (depends_on). They are started from the least on, and stopped from
/// the most on, so that none looks for one that is not there.
pub fn ranks(ones: &[&Container]) -> Vec<usize> {
    let mut ranks = vec![0; ones.len()];
    let needs: BTreeMap<usize, Vec<usize>> = (0..ones.len())
        .map(|at| {
            let others = (0..ones.len()).filter(|other| *other != at && ones[at].needs(ones[*other]));
            (at, others.collect())
        })
        .collect();
    // Two that need each other would go up for ever.
    for _ in 0..ones.len() {
        for (at, others) in &needs {
            let after = others.iter().map(|other| ranks[*other] + 1).max().unwrap_or(0);
            ranks[*at] = after.min(ones.len());
        }
    }
    ranks
}

#[cfg(test)]
mod tests {
    use super::super::daemon::tests::Fake;
    use super::super::tests::{id, told};
    use super::super::{Told, writers};
    use super::*;
    use crate::config::Plan;
    use crate::containers::{Containers, Here, Sockets};
    use crate::disks::Watch;
    use crate::store::tests::{local_storage, plan_on, store_in};
    use serde_json::json;
    use std::sync::Arc;

    /// One that stands still, stopped or paused.
    fn standing(last: char, name: &str, paused: bool) -> Standing {
        Standing {
            runtime: "docker".into(),
            id: id(last),
            name: name.into(),
            paused,
            rank: 0,
            since: 0,
        }
    }

    #[test]
    fn how_a_container_is() {
        let now = |state: Value, more: Value| {
            let mut told = json!({"Id": id('a'), "State": state, "HostConfig": {}, "Config": {}});
            for (part, values) in more.as_object().unwrap() {
                told[part] = values.clone();
            }
            Now::read(&told)
        };
        let running = now(json!({"Running": true, "ExitCode": 0}), json!({}));
        assert_eq!((running.runs, running.paused, running.is_removed), (true, false, false));
        assert_eq!((running.grace, running.failed(), running.has_settled()), (GRACE, None, true));
        // Podman says of one that is paused that it does not run.
        let paused = now(json!({"Status": "paused", "Running": false, "Paused": true}), json!({}));
        assert_eq!((paused.runs, paused.paused), (true, true));
        assert!(now(json!({"Running": false, "Restarting": true}), json!({})).runs);
        let ended = |code: i64| now(json!({"Running": false, "ExitCode": code}), json!({}));
        assert_eq!(
            (ended(0).failed(), ended(137).failed(), ended(137).runs),
            (None, Some(137), false)
        );
        assert!(now(json!({"Running": true}), json!({"HostConfig": {"AutoRemove": true}})).is_removed);
        for (given, grace) in [
            (json!(45), 45),
            (json!(0), 0),
            (json!(-1), 600),
            (json!(9999), 600),
            (Value::Null, 10),
        ] {
            let told = now(json!({"Running": true}), json!({"Config": {"StopTimeout": given}}));
            assert_eq!(told.grace, grace, "{given}");
        }
        for (health, settled) in [("starting", false), ("healthy", true), ("unhealthy", true)] {
            let told = now(json!({"Running": true, "Health": {"Status": health}}), json!({}));
            assert_eq!(told.has_settled(), settled, "{health}");
        }
        assert!(now(json!({"Running": false, "Health": {"Status": "starting"}}), json!({})).has_settled());
    }

    #[tokio::test]
    async fn stands_still_and_goes_on() {
        let dir = tempfile::tempdir().unwrap();
        let list = json!([told('a', "app", "nginx", "", &[]), told('b', "job", "nginx", "", &[])]);
        let fake = Fake::start(dir.path(), "docker.sock", list);
        fake.set(|answers| {
            answers.acts = Some(dir.path().to_path_buf());
            answers.whole.insert("job".into(), json!({"Config": {"StopTimeout": 1}}));
        });
        let is = |name: &str| std::fs::read_to_string(dir.path().join(name)).unwrap();
        for (paused, state) in [(false, "exited"), (true, "paused")] {
            let app = standing('a', "app", paused);
            let now = Now::of(&fake.socket, &app.id).await.unwrap().unwrap();
            assert_eq!(stand_still(&fake.socket, &app, &now).await, Ok(()));
            assert_eq!(is("app"), state);
            assert_eq!(go_on(&fake.socket, &app).await, Ok(Went::On));
            assert_eq!(is("app"), "running");
            assert_eq!(go_on(&fake.socket, &app).await, Ok(Went::Before));
        }
        assert_eq!(fake.done(), ["stop app", "start app", "pause app", "unpause app"]);
        // It is waited for as long as it says that it may take to end, and longer where its daemon has much to do.
        let job = standing('b', "job", false);
        let now = Now::of(&fake.socket, "job").await.unwrap().unwrap();
        fake.set(|answers| {
            let slow = Duration::from_secs(1) + DONE_TIME + Duration::from_millis(300);
            answers.takes.insert("stop job".into(), slow);
            answers.takes.insert("pause app".into(), slow);
        });
        let app = standing('a', "app", true);
        let runs = Now::of(&fake.socket, "app").await.unwrap().unwrap();
        let both = tokio::join!(stand_still(&fake.socket, &job, &now), stand_still(&fake.socket, &app, &runs));
        assert_eq!(both, (Ok(()), Ok(())));
        assert_eq!(go_on(&fake.socket, &app).await, Ok(Went::On));
        assert!(fake.paths().contains(&format!("/containers/{}/stop?t=1", id('b'))));
        // Made anew meanwhile it has another ID; gone, there is nothing to be done.
        let old = standing('c', "job", false);
        assert_eq!(go_on(&fake.socket, &old).await, Ok(Went::On));
        assert_eq!(go_on(&fake.socket, &standing('c', "other", false)).await, Ok(Went::Gone));
        // Paused, and ended since: its daemon has its own way with those that ran when the machine was turned off.
        fake.set(|answers| answers.is_now("app", "exited"));
        assert_eq!(go_on(&fake.socket, &standing('a', "app", true)).await, Ok(Went::Gone));
        assert_eq!(is("app"), "exited");
        // What the daemon says when it does not do it, and when nobody answers.
        fake.set(|answers| {
            answers.cannot.insert("start app".into(), "port is already allocated".into());
        });
        let app = standing('a', "app", false);
        assert_eq!(go_on(&fake.socket, &app).await, Err("port is already allocated".into()));
        let nobody = go_on(&dir.path().join("none"), &app).await;
        assert_eq!(nobody, Err("there is no socket to ask it at".into()));
    }

    #[tokio::test]
    async fn waits_for_one_to_be_well() {
        let dir = tempfile::tempdir().unwrap();
        let fake = Fake::start(dir.path(), "docker.sock", json!([told('a', "db", "nginx", "", &[])]));
        let health = |state: &str| json!({"State": {"Health": {"Status": state}}});
        fake.set(|answers| {
            answers.acts = Some(dir.path().to_path_buf());
            answers.whole.insert("db".into(), health("starting"));
        });
        let begun = std::time::Instant::now();
        let waits = async {
            tokio::time::sleep(Duration::from_millis(200)).await;
            fake.set(|answers| {
                answers.whole.insert("db".into(), health("healthy"));
            });
        };
        let settles = settled(&fake.socket, "db");
        tokio::join!(settles, waits);
        let took = begun.elapsed();
        assert!(took >= Duration::from_millis(200) && took < WELL_TIME, "{took:?}");
        // One that never says so is not waited for without end.
        fake.set(|answers| {
            answers.whole.insert("db".into(), health("starting"));
        });
        let begun = std::time::Instant::now();
        settled(&fake.socket, "db").await;
        assert!(begun.elapsed() >= WELL_TIME && begun.elapsed() < WELL_TIME * 3);
    }

    /// A look at the containers of a plan of folders: which of them stand still, by name.
    struct Machine {
        /// Its files.
        dir: tempfile::TempDir,
        /// The daemon.
        fake: Fake,
        /// Looks at it.
        containers: Containers,
        /// The plan.
        plan: Plan,
    }

    impl Machine {
        /// With a plan of the folder data, for these containers.
        async fn new(named: &[&str]) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let store = Arc::new(store_in(dir.path()));
            for folder in ["data/app", "data/db", "data/conf", "more"] {
                std::fs::create_dir_all(dir.path().join(folder)).unwrap();
            }
            let disk = local_storage(&store, dir.path(), "disk").await;
            let data = dir.path().join("data");
            let document = json!({"paths": [data], "containers": named, "containers_meanwhile": "stop"});
            let plan = plan_on(&store, dir.path(), &disk, "main", document).await;
            let fake = Fake::start(dir.path(), "docker.sock", json!([]));
            store.set_sockets(Sockets::of(&[("docker", &fake.socket)]));
            let disks = Arc::new(Watch::new(crate::disks::tests::paths_in(dir.path())));
            let containers = Containers::new(store, disks, Here::Machine);
            Self {
                dir,
                fake,
                containers,
                plan,
            }
        }

        /// A container of the project cloud, with a folder at /x; what it needs of docker compose, and the network it uses.
        fn one(&self, last: char, name: &str, folder: &str, writes: bool, after: &str, network: &str) -> Value {
            let at = self.dir.path().join(folder).to_string_lossy().into_owned();
            let mounts = [("bind", "", at.as_str(), "/x", writes)];
            let mut one = told(last, name, "nginx", "cloud", if folder.is_empty() { &[] } else { &mounts });
            one["Labels"]["com.docker.compose.service"] = json!(name);
            one["Labels"]["com.docker.compose.depends_on"] = json!(after);
            one["HostConfig"] = json!({"NetworkMode": network});
            one
        }

        /// What there is now.
        async fn told(&self, list: Vec<Value>) -> Told {
            self.fake.set(|answers| answers.list = json!(list));
            self.containers.look().await
        }

        /// Which stand still, for the folders of the plan or for some paths.
        async fn still(&self, list: Vec<Value>, paths: Option<&[&str]>, stopped: bool) -> Vec<String> {
            let told = self.told(list).await;
            let at = |path: &&str| self.dir.path().join(path).to_string_lossy().into_owned();
            let paths = paths.map_or_else(|| self.plan.paths.clone(), |paths| paths.iter().map(at).collect());
            let ones = writers(&self.plan, &paths, &told, stopped, &Container::runs);
            ones.iter().map(|one| one.name.clone()).collect()
        }
    }

    #[tokio::test]
    async fn only_those_that_may_write_to_what_is_backed_up() {
        let machine = Machine::new(&["docker:cloud/*"]).await;
        let app = machine.one('a', "app", "data/app", true, "", "bridge");
        let reads = machine.one('b', "reads", "data/conf", false, "", "bridge");
        let elsewhere = machine.one('c', "elsewhere", "more", true, "", "bridge");
        let empty = machine.one('d', "empty", "", true, "", "bridge");
        let mut stopped = machine.one('e', "stopped", "data/db", true, "", "bridge");
        stopped["State"] = json!("exited");
        let mut paused = machine.one('f', "paused", "data/db", true, "", "bridge");
        paused["State"] = json!("paused");
        let all = vec![app.clone(), reads, elsewhere, empty, stopped, paused];
        assert_eq!(machine.still(all, None, true).await, ["app"]);
        // One that is of no plan is left alone, though it writes there.
        let mut stranger = app.clone();
        stranger["Labels"] = json!({});
        assert!(machine.still(vec![stranger], None, true).await.is_empty());
        // One that its daemon starts again and again writes too.
        let mut restarts = app.clone();
        restarts["State"] = json!("restarting");
        assert_eq!(machine.still(vec![restarts], None, true).await, ["app"]);
        // Of a restore only those that have what is written over: what is in a folder of theirs, or has one in it.
        let db = machine.one('b', "db", "data/db", true, "", "bridge");
        let both = || vec![app.clone(), db.clone()];
        assert_eq!(machine.still(both(), Some(&["data/app/a.txt"]), true).await, ["app"]);
        assert_eq!(machine.still(both(), Some(&["data/db"]), true).await, ["db"]);
        assert_eq!(machine.still(both(), Some(&["data"]), true).await, ["app", "db"]);
        assert!(machine.still(both(), Some(&["data/conf"]), true).await.is_empty());
        // What a plan leaves out is not read.
        let mut plan = machine.plan.clone();
        plan.excludes = vec![machine.dir.path().join("data/db").to_string_lossy().into_owned()];
        let told = machine.told(both()).await;
        let ones = writers(&plan, &plan.paths, &told, true, &Container::runs);
        assert_eq!(ones.iter().map(|one| one.name.as_str()).collect::<Vec<_>>(), ["app"]);
    }

    #[tokio::test]
    async fn those_that_use_the_network_of_one_stop_with_it() {
        let machine = Machine::new(&["docker:vpn"]).await;
        let vpn = machine.one('a', "vpn", "data/app", true, "", "bridge");
        let by_id = machine.one('b', "torrent", "", true, "", &format!("container:{}", id('a')));
        let by_name = machine.one('c', "indexer", "", true, "", "container:torrent");
        let other = machine.one('d', "web", "", true, "", "container:web2");
        let all = vec![vpn, by_id, by_name, other];
        assert_eq!(machine.still(all.clone(), None, true).await, ["vpn", "torrent", "indexer"]);
        // Paused it keeps its network.
        assert_eq!(machine.still(all.clone(), None, false).await, ["vpn"]);
        let told = machine.told(all).await;
        let ones = writers(&machine.plan, &machine.plan.paths, &told, true, &Container::runs);
        assert_eq!(ranks(&ones), [0, 1, 2]);
    }

    /// Podman does not say in its list whose network a container uses: it is asked for each one that runs.
    #[tokio::test]
    async fn a_network_that_the_list_does_not_say() {
        let machine = Machine::new(&["docker:vpn"]).await;
        let silent = |mut one: Value| {
            one.as_object_mut().unwrap().remove("HostConfig");
            one
        };
        let mut stopped = silent(machine.one('d', "stopped", "", true, "", ""));
        stopped["State"] = json!("exited");
        let list = vec![
            silent(machine.one('a', "vpn", "data/app", true, "", "")),
            silent(machine.one('b', "torrent", "", true, "", "")),
            machine.one('c', "web", "", true, "", "bridge"),
            stopped,
        ];
        machine.fake.set(|answers| {
            answers.acts = Some(machine.dir.path().to_path_buf());
            let mode = json!({"HostConfig": {"NetworkMode": format!("container:{}", id('a'))}});
            answers.whole.insert("torrent".into(), mode);
        });
        let mut told = machine.told(list).await;
        let ones = |told: &Told| -> Vec<String> {
            let ones = writers(&machine.plan, &machine.plan.paths, told, true, &Container::runs);
            ones.iter().map(|one| one.name.clone()).collect()
        };
        assert_eq!(ones(&told), ["vpn"]);
        machine.fake.set(|answers| answers.asked.clear());
        machine.containers.learn_networks(&mut told).await;
        assert_eq!(ones(&told), ["vpn", "torrent"]);
        // Each once: not one that said it, nor one that does not run.
        assert_eq!(machine.fake.paths().len(), 2, "{:?}", machine.fake.paths());
    }

    #[tokio::test]
    async fn each_is_started_after_what_it_needs() {
        let machine = Machine::new(&["docker:cloud/*"]).await;
        let one = |last: char, name: &str, after: &str| machine.one(last, name, "data", true, after, "bridge");
        // One of another project, whose services have the same names, needs none of these and is needed by none.
        let mut elsewhere = one('e', "db", "web:service_started:false");
        elsewhere["Labels"]["com.docker.compose.project"] = json!("other");
        elsewhere["Names"] = json!(["/other-db"]);
        let list = vec![
            one('a', "web", "app:service_started:false"),
            one('b', "app", "db:service_healthy:true,cache:service_started:false"),
            one('c', "db", ""),
            one('d', "cache", "gone:service_started:false"),
            elsewhere,
        ];
        let told = machine.told(list).await;
        let ones: Vec<&Container> = told.containers.iter().collect();
        let of = |ones: &[&Container]| -> BTreeMap<String, usize> {
            ones.iter().map(|one| one.name.clone()).zip(ranks(ones)).collect()
        };
        let all = [("web", 2), ("app", 1), ("db", 0), ("cache", 0), ("other-db", 0)];
        assert_eq!(of(&ones), all.map(|(name, rank)| (name.to_string(), rank)).into());
        // Two that need each other, and one after them: none is left out, and it ends.
        let list = vec![
            one('a', "a", "b:service_started:false"),
            one('b', "b", "a:service_started:false"),
            one('c', "c", "a:service_started:false"),
        ];
        let told = machine.told(list).await;
        let ones: Vec<&Container> = told.containers.iter().collect();
        let ranks = ranks(&ones);
        assert_eq!(ranks.len(), 3);
        assert!(ranks.iter().all(|rank| *rank <= 3), "{ranks:?}");
        assert!(super::ranks(&[]).is_empty());
    }

    /// The daemon whose socket QUICKREST_TEST_DOCKER names, Docker's or Podman's, with containers of the image
    /// QUICKREST_TEST_IMAGE (tests/shell-image.sh makes one): what it tells of them, and does of what it is asked, is what
    /// all this stands on.
    #[tokio::test]
    async fn real_daemon_stops_and_starts_containers() {
        let named = |name: &str| std::env::var(name).ok();
        let (Some(socket), Some(image)) = (named("QUICKREST_TEST_DOCKER"), named("QUICKREST_TEST_IMAGE")) else {
            return;
        };
        let (dir, socket) = (tempfile::tempdir().unwrap(), Path::new(&socket));
        let project = format!("quickrest-{}", std::process::id());
        let name = |name: &str| format!("{project}-{name}");
        let folder = dir.path().join("data");
        std::fs::create_dir_all(&folder).unwrap();
        let state = || {
            std::fs::read_to_string(folder.join("state"))
                .unwrap_or_default()
                .trim()
                .to_string()
        };
        let post = async |path: String, body: Value| ask(socket, Method::POST, &path, Some(&body)).await.unwrap();
        // It writes that it is open, and that it was closed, when it is given the time to.
        let says = "trap 'echo closed > /x/state; exit 0' TERM; echo open > /x/state; while :; do sleep 0.1 & wait $!; done";
        let waits = "trap 'exit 0' TERM; while :; do sleep 0.1 & wait $!; done";
        let bind = format!("{}:/x", folder.display());
        for (one, script, network, removed, after) in [
            ("app", says, "none".to_string(), false, "gone:service_started:false"),
            ("with", waits, format!("container:{}", name("app")), false, ""),
            ("job", waits, "none".to_string(), true, "app:service_started:false"),
        ] {
            let document = json!({
                "Image": image, "Cmd": ["/bin/sh", "-c", script], "StopTimeout": 7,
                "Labels": {
                    "com.docker.compose.project": project, "com.docker.compose.service": one,
                    "com.docker.compose.depends_on": after,
                },
                "HostConfig": {
                    "Binds": if one == "with" { json!([]) } else { json!([bind]) },
                    "NetworkMode": network, "AutoRemove": removed, "SecurityOpt": ["label=disable"],
                },
            });
            let (status, made) = post(format!("/containers/create?name={}", name(one)), document).await;
            assert_eq!(status, 201, "{made}");
            let (status, said) = post(format!("/containers/{}/start", name(one)), Value::Null).await;
            assert_eq!(status, 204, "{said}");
        }
        let store = Arc::new(store_in(dir.path()));
        let disk = local_storage(&store, dir.path(), "disk").await;
        let document =
            json!({"paths": [folder], "containers": [format!("docker:{project}/*")], "containers_meanwhile": "stop"});
        let plan = plan_on(&store, dir.path(), &disk, "main", document).await;
        store.set_sockets(Sockets::of(&[("docker", socket)]));
        let disks = Arc::new(Watch::new(crate::disks::tests::paths_in(dir.path())));
        let looker = Containers::new(store, disks, Here::Machine);
        let mut told = looker.look().await;
        looker.learn_networks(&mut told).await;
        let mut ones = writers(&plan, &plan.paths, &told, true, &Container::runs);
        ones.sort_by_key(|one| one.name.clone());
        let names: Vec<&str> = ones.iter().map(|one| one.name.as_str()).collect();
        assert_eq!(names, [name("app"), name("job"), name("with")]);
        assert_eq!(ranks(&ones), [0, 1, 1], "each after the one that it needs");
        let now = async |one: &str| Now::of(socket, &name(one)).await.unwrap();
        assert!(now("job").await.unwrap().is_removed && !now("app").await.unwrap().is_removed);
        assert_eq!((now("app").await.unwrap().grace, now("nobody").await), (7, None));
        for (paused, after) in [(false, "closed"), (true, "open")] {
            for _ in 0..100 {
                if state() == "open" {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            // Stopped, the one that needs its network goes first.
            let order: &[usize] = if paused { &[0] } else { &[2, 0] };
            let still: Vec<Standing> = order.iter().map(|at| Standing::new(ones[*at], paused, 0, 0)).collect();
            for one in &still {
                let now = Now::of(socket, &one.id).await.unwrap().unwrap();
                assert!(now.runs && !now.paused, "{now:?}");
                assert_eq!(stand_still(socket, one, &now).await, Ok(()));
                let now = Now::of(socket, &one.id).await.unwrap().unwrap();
                assert_eq!((now.runs, now.paused, now.failed()), (paused, paused, None), "{now:?}");
            }
            assert_eq!(state(), after);
            for one in still.iter().rev() {
                assert_eq!(go_on(socket, one).await, Ok(Went::On));
                settled(socket, &one.id).await;
                assert_eq!(go_on(socket, one).await, Ok(Went::Before));
            }
            let now = now("app").await.unwrap();
            assert!(now.runs && !now.paused && now.has_settled(), "{now:?}");
        }
        for one in ["with", "job", "app"] {
            let path = format!("/containers/{}?force=true&v=true", name(one));
            let (status, said) = ask(socket, Method::DELETE, &path, None).await.unwrap();
            assert!(status < 300, "{one}: {said}");
        }
        assert_eq!(go_on(socket, &Standing::new(ones[0], false, 0, 0)).await, Ok(Went::Gone));
    }
}
