use super::pace::Pace;
use super::pruning::prune_args;
use super::*;
use crate::deletions::Deletion;
use crate::history::Filter;
use crate::procs::tests::program;
use crate::rclone::tests::fake_rclone_reading;
use crate::restic::tests::{fake_restic, leave_lock, leave_lock_until};
use crate::restoring;
use crate::store::tests::{has_recovery_key, local_storage, plan_on, store_in, store_with};
use std::os::unix::fs::PermissionsExt;

mod late;
mod roundtrip;

/// An engine on a store in dir, with a global key, one local repository and one plan of data/.
pub(super) async fn setup(dir: &std::path::Path) -> (Arc<Engine>, String, String) {
    setup_with(dir, store_in(dir)).await
}

/// The same, with a store of its own.
async fn setup_with(dir: &std::path::Path, store: Store) -> (Arc<Engine>, String, String) {
    setup_by(dir, store, fake_restic(dir).0).await
}

/// The same, with a restic of its own.
async fn setup_by(dir: &std::path::Path, store: Store, restic: Restic) -> (Arc<Engine>, String, String) {
    let store = Arc::new(store);
    store.set_global_key("global-key-123").await.unwrap();
    let disk = local_storage(&store, dir, "disk").await;
    std::fs::create_dir_all(dir.join("data/docs")).unwrap();
    std::fs::write(dir.join("data/docs/a.txt"), "hello").unwrap();
    let plan = plan_on(
        &store,
        dir,
        &disk,
        "main",
        json!({"retention": {"keep_last": 2, "keep_daily": 0, "keep_weekly": 0, "keep_monthly": 0}, "prune_budget": 50}),
    )
    .await;
    let repo = store.config().repo(&plan.id).unwrap().clone();
    let logs = LogBuffer::new(1000, false);
    let engine = Engine::new(store, Arc::new(restic), logs, "testhost", dir.join("tmp"), false);
    let init = engine
        .restic
        .run(
            &engine.store.target(&repo, None).unwrap(),
            &["init".into()],
            None,
            None,
            None,
            false,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(init.exit_code, 0);
    (engine, repo.id, plan.id)
}

/// Run an operation and wait for its end.
pub(super) async fn run(engine: &Arc<Engine>, kind: &str, repo: &str, plan: Option<&str>, params: Value) -> Arc<Operation> {
    let op = engine.submit(kind, repo, plan, "manual", params).await.unwrap();
    op.finished().await;
    op
}

/// An operation that breaks, for a fault of QuickRest's own (Engine::run knows it in the tests).
pub(super) const BREAKS: &str = "breaks";

/// A fault inside an operation ends it as a failure, recorded and told; the plan's next one runs.
#[tokio::test]
async fn an_operation_that_breaks_ends_and_is_told() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, repo, plan) = setup(dir.path()).await;
    let told = Arc::new(Mutex::new(Vec::new()));
    let kept = Arc::clone(&told);
    engine.set_on_done(Box::new(move |op| lock(&kept).push((op.status(), op.error_code()))));
    for _ in 0..2 {
        let op = tokio::time::timeout(Duration::from_secs(10), run(&engine, BREAKS, &repo, Some(&plan), Value::Null));
        let op = op.await.expect("it ends");
        assert_eq!(
            (op.status(), op.error_code()),
            (FAILED.to_string(), Some("internal_error".into()))
        );
        let kept = engine.history.get(op.id).unwrap().unwrap();
        assert!(kept.row.error.unwrap_or_default().contains("a fault of its own"));
        assert_eq!((kept.row.status.as_str(), engine.active_count()), (FAILED, 0));
    }
    assert_eq!(
        *lock(&told),
        [
            (FAILED.to_string(), Some("internal_error".to_string())),
            (FAILED.into(), Some("internal_error".into()))
        ]
    );
}

/// A snapshot dated ten years from now, as a clock that was wrong leaves it, is the newest for restic: a
/// retention of the last two would keep it and remove every other backup but one, with a success each night.
/// It waits and says why, asked for by hand too, in the repository and in its copy, until that one is gone.
#[tokio::test]
async fn a_snapshot_of_the_future_stops_the_retention() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, repo, plan) = setup(dir.path()).await;
    let far = local_storage(&engine.store, dir.path(), "far").await;
    let mut document = serde_json::to_value(engine.store.config().plan(&plan).unwrap()).unwrap();
    document["replicas"] = json!([{"storage": far, "path": "copy"}]);
    engine.store.save_plan(Some(&plan), &document).await.unwrap();
    let copy = engine.store.config().plan(&plan).unwrap().replicas[0].id.clone();
    let stop = CancellationToken::new();
    let target = |repo: &str| engine.store.target(engine.store.config().repo(repo).unwrap(), None).unwrap();
    let restic = async |repo: &str, arguments: &[&str]| {
        let arguments: Vec<String> = arguments.iter().map(ToString::to_string).collect();
        let done = engine
            .restic
            .run(&target(repo), &arguments, None, None, None, false, &stop)
            .await;
        assert_eq!(done.unwrap().exit_code, 0, "{arguments:?}");
    };
    restic(&copy, &["init"]).await;
    let tag = format!("--tag=qr-plan-{plan}");
    let years = async |repo: &str| {
        let listed = engine.restic.json(&target(repo), &["snapshots", &tag], &stop).await.unwrap();
        let mut years: Vec<String> = listed
            .as_array()
            .unwrap()
            .iter()
            .map(|one| one["time"].as_str().unwrap()[..4].into())
            .collect();
        years.sort();
        let now = years.iter().filter(|year| *year != "2096").count();
        (now, years.len() - now)
    };
    let backup = async || run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await;
    assert_eq!(backup().await.status(), SUCCESS);
    // The clock is wrong for one night.
    let data = dir.path().join("data").to_string_lossy().into_owned();
    restic(&repo, &["backup", "--time=2096-01-01 00:00:00", &tag, "--", &data]).await;
    let db = rusqlite::Connection::open(dir.path().join("history.db")).unwrap();
    let when = |at: f64| db.execute("UPDATE operations SET started = ?1 WHERE id = 1", [at]).unwrap();
    when(3_976_214_400.0);
    for made in 2..5 {
        let op = backup().await;
        assert_eq!(
            (op.status(), op.error_code()),
            (WARNING.to_string(), Some("clock_wrong".into()))
        );
        let told = op.with_log();
        let why = told["error"].as_str().unwrap();
        assert!(
            why.contains(" is dated 2096-01-01 ") || why.contains(" is dated 2095-12-31 "),
            "{why}"
        );
        assert_eq!((years(&repo).await, years(&copy).await), ((made, 1), (made, 1)));
        // Once seen, it is looked for until it is gone, whatever the history still has; in a copy too that
        // was not looked at yet.
        when(1.0);
        if made == 2 {
            engine.history.delete_meta(&format!("ahead:{copy}")).unwrap();
        }
    }
    let asked = run(&engine, FORGET, &repo, Some(&plan), Value::Null).await;
    assert_eq!(
        (asked.status(), asked.error_code()),
        (WARNING.to_string(), Some("clock_wrong".into()))
    );
    // The restore test is of the last one made.
    assert_eq!(run(&engine, VERIFY, &repo, None, Value::Null).await.status(), SUCCESS);
    let kept = engine.history.get_meta(&format!("verified:{repo}")).unwrap().unwrap();
    let tested = serde_json::from_str::<Value>(&kept).unwrap()["snapshot"].clone();
    let listed = engine.restic.json(&target(&repo), &["snapshots", &tag], &stop).await.unwrap();
    let ahead = |one: &&Value| one["time"].as_str().unwrap().starts_with("2096");
    let of_now = listed.as_array().unwrap().iter().filter(|one| !ahead(one));
    assert_eq!(tested, of_now.max_by_key(|one| one["time"].to_string()).unwrap()["id"]);
    assert_eq!(years(&repo).await, (4, 1));
    // Deleted in the repository alone: the copy still has it, and says so.
    let gone = async |repo: &str| {
        let listed = engine.restic.json(&target(repo), &["snapshots", &tag], &stop).await.unwrap();
        let listed = listed.as_array().unwrap().iter();
        let one = listed
            .clone()
            .find(|one| one["time"].as_str().unwrap().starts_with("2096"))
            .unwrap();
        restic(repo, &["forget", "--", one["id"].as_str().unwrap()]).await;
    };
    gone(&repo).await;
    let op = backup().await;
    assert_eq!(
        (op.status(), op.error_code()),
        (WARNING.to_string(), Some("clock_wrong".into()))
    );
    assert!(
        op.with_log()["error"].as_str().unwrap().contains("far"),
        "{}",
        op.with_log()["error"]
    );
    assert_eq!((years(&repo).await, years(&copy).await), ((2, 0), (5, 1)));
    gone(&copy).await;
    assert_eq!(backup().await.status(), SUCCESS);
    assert_eq!((years(&repo).await, years(&copy).await), ((2, 0), (2, 0)));
    let marks = [&repo, &copy].map(|repo| engine.history.get_meta(&format!("ahead:{repo}")).unwrap());
    assert_eq!(marks, [None, None]);
}

/// The configuration saved ten times by a clock that was years ahead: each new one stays, and one of those
/// goes in its place. By a count of the newest the new one would go as soon as it is saved.
#[tokio::test]
async fn configurations_of_the_future_make_room() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, repo, plan) = setup(dir.path()).await;
    let target = || engine.store.target(engine.store.config().repo(&repo).unwrap(), None).unwrap();
    let (tag, stop) = (format!("--tag={CONFIG_TAG}"), CancellationToken::new());
    for day in 1..=CONFIG_KEEP {
        let time = format!("--time=2096-01-{day:02} 00:00:00");
        let arguments = ["backup", "--stdin", "--stdin-filename=c.json", &tag, &time].map(str::to_string);
        let made = engine.restic.run_input(&target(), &arguments, b"{}".to_vec(), &stop).await;
        assert_eq!(made.unwrap().exit_code, 0);
    }
    for changes in 1..=2 {
        let mut document = serde_json::to_value(engine.store.config().plan(&plan).unwrap()).unwrap();
        document["name"] = json!(format!("main {changes}"));
        engine.store.save_plan(Some(&plan), &document).await.unwrap();
        assert_eq!(run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await.status(), SUCCESS);
        let saved = engine.restic.json(&target(), &["snapshots", &tag], &stop).await.unwrap();
        let mut times: Vec<String> = saved
            .as_array()
            .unwrap()
            .iter()
            .map(|one| one["time"].as_str().unwrap()[..10].into())
            .collect();
        times.sort();
        assert_eq!(times.len(), CONFIG_KEEP);
        // The oldest of the others is the one that goes.
        assert_eq!(times[changes], format!("2096-01-{:02}", changes + 1), "{times:?}");
    }
}

/// On a machine that knows nothing of the plan's backups, the repository is asked at the first one.
#[tokio::test]
async fn a_new_machine_looks_for_snapshots_of_the_future() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, repo, plan) = setup(dir.path()).await;
    let target = engine.store.target(engine.store.config().repo(&repo).unwrap(), None).unwrap();
    let data = dir.path().join("data").to_string_lossy().into_owned();
    let (tag, stop) = (format!("--tag=qr-plan-{plan}"), CancellationToken::new());
    let arguments = ["backup", "--time=2096-01-01 00:00:00", &tag, "--", &data].map(str::to_string);
    let made = engine.restic.run(&target, &arguments, None, None, None, false, &stop).await;
    assert_eq!(made.unwrap().exit_code, 0);
    for _ in 0..2 {
        let op = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await;
        assert_eq!(
            (op.status(), op.error_code()),
            (WARNING.to_string(), Some("clock_wrong".into()))
        );
    }
}

/// The operations of a plan can be kept from starting for a moment, when none of them is queued or runs:
/// those of another plan are no reason, and what is asked for meanwhile runs after.
#[tokio::test]
async fn nothing_starts_while_a_plan_is_still() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, repo, plan) = setup(dir.path()).await;
    let gate = dir.path().join("gate");
    let hook = format!("#!/bin/sh\nwhile [ ! -e {} ]; do sleep 0.05; done\n", gate.display());
    std::fs::set_permissions(dir.path().join("hooks"), std::fs::Permissions::from_mode(0o755)).unwrap();
    crate::procs::tests::program(&dir.path().join("hooks/wait.sh"), &hook);
    let mut document = serde_json::to_value(engine.store.config().plan(&plan).unwrap()).unwrap();
    document["hooks"] = json!({"before": "wait.sh"});
    engine.store.save_plan(Some(&plan), &document).await.unwrap();
    let runs = engine
        .submit(BACKUP, &repo, Some(&plan), "manual", Value::Null)
        .await
        .unwrap();
    assert!(engine.still(&plan).await.is_none(), "its backup runs");
    let still = engine.still("another").await.expect("nothing of that one runs");
    let asked = engine.submit(STATS, &repo, None, "manual", Value::Null);
    tokio::pin!(asked);
    assert!(tokio::time::timeout(Duration::from_millis(200), &mut asked).await.is_err());
    assert_eq!(engine.active_count(), 1);
    drop(still);
    let size = tokio::time::timeout(Duration::from_secs(20), asked).await.unwrap().unwrap();
    // One on a repository of the plan, that names no plan, is one of its own too.
    std::fs::write(&gate, "").unwrap();
    runs.finished().await;
    size.finished().await;
    assert_eq!((runs.status().as_str(), size.status().as_str()), (SUCCESS, SUCCESS));
    let keys = engine.change_keys().unwrap();
    assert!(engine.still(&plan).await.is_none(), "its keys are being changed");
    drop(keys);
    while engine.active_count() > 0 {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(engine.still(&plan).await.is_some());
    let _held = engine.hold().await.unwrap();
    assert!(engine.still(&plan).await.is_none(), "the state is being replaced");
}

/// A console command's log keeps its last lines and counts those dropped; other
/// operations' logs only keep their last lines.
#[tokio::test]
async fn console_log_counts_what_it_drops() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, repo, plan) = setup(dir.path()).await;
    let op = run(&engine, COMMAND, &repo, Some(&plan), json!({"args": ["version"]})).await;
    let mut state = lock(&op.state).clone();
    let before = state.log.len();
    for n in 0..OP_LOG_LINES {
        state.push_log(&n.to_string(), true);
    }
    assert_eq!(state.log.len(), OP_LOG_LINES);
    assert_eq!(state.summary["log_dropped"], json!(before));
    assert_eq!(state.log.front().map(String::as_str), Some("0"));
    let mut other = lock(&op.state).clone();
    for n in 0..OP_LOG_LINES {
        other.push_log(&n.to_string(), false);
    }
    assert!(!other.summary.contains_key("log_dropped"));
}

/// After a repair, restic reads again the files that the repository had lost parts of, and tells of each as
/// of one it could not read: the backup is whole, and its warning says what happened. Not so when some
/// file could not be read too.
#[tokio::test]
async fn files_stored_again_are_not_files_that_could_not_be_read() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, repo, plan) = setup(dir.path()).await;
    let backup = async || run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await.with_log();
    std::fs::write(dir.path().join("stored-again"), "/srv/a /srv/b").unwrap();
    let told = backup().await;
    let summary = &told["summary"];
    assert_eq!(
        (&told["status"], &told["error_code"]),
        (&json!(WARNING), &json!("backup_mended"))
    );
    assert_eq!(
        (&told["error"], &summary["files_again"]),
        (&json!("Files stored again: 2"), &json!(2))
    );
    assert!(
        summary.get("file_errors").is_none() && summary.get("lacks").is_none(),
        "{summary}"
    );
    let log = told["log"].to_string();
    assert!(log.contains("Stored again, the repository had lost parts of it: /srv/a") && !log.contains("Cannot read"));
    let closed = dir.path().join("data/closed.txt");
    std::fs::write(&closed, "x").unwrap();
    std::fs::set_permissions(&closed, std::fs::Permissions::from_mode(0o000)).unwrap();
    let told = backup().await;
    assert_eq!(told["error_code"], "backup_incomplete");
    assert_eq!(
        (&told["summary"]["file_errors"], &told["summary"]["files_again"]),
        (&json!(1), &json!(2))
    );
    std::fs::remove_file(dir.path().join("stored-again")).unwrap();
    std::fs::remove_file(&closed).unwrap();
    assert_eq!(backup().await["status"], SUCCESS);
}

/// A repair of packs from the console leaves a copy of each where it runs: that is a folder of its own
/// in the one of the files of a moment, that goes with it, and not the root of the machine.
#[tokio::test]
async fn a_repair_of_packs_has_a_folder_of_its_own() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, repo, plan) = setup(dir.path()).await;
    for _ in 0..2 {
        let args = json!({"args": ["repair", "packs", "8601c941", "918ce02d"]});
        let op = run(&engine, COMMAND, &repo, Some(&plan), args).await;
        assert_eq!(op.status(), SUCCESS, "{:?}", op.row());
        let log = op.with_log()["log"].to_string();
        let place = format!("saved 2 packs in {}/.packs-", engine.tmp_dir.display());
        assert!(log.contains(&place), "{log}");
    }
    let left: Vec<_> = std::fs::read_dir(&engine.tmp_dir).unwrap().flatten().collect();
    assert!(left.is_empty(), "{left:?}");
}

/// A storage with Wake-on-LAN is woken before an operation, then not again for WAKE_FRESH.
#[tokio::test]
async fn wakes_the_storage_first() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, repo, _) = setup(dir.path()).await;
    let storage = engine.store.config().repo(&repo).unwrap().storage.clone();
    let mut data = serde_json::to_value(engine.store.config().storage(&storage).unwrap()).unwrap();
    data["wake_mac"] = json!("02:00:00:00:00:01");
    data["wake_broadcast"] = json!("127.0.0.1");
    data["wake_wait"] = json!(10);
    engine.store.save_storage(Some(&storage), &data).await.unwrap();
    let first = run(&engine, UNLOCK, &repo, None, Value::Null).await;
    let log = first.with_log()["log"].to_string();
    assert!(
        log.contains("Waking disk (02:00:00:00:00:01)") && log.contains("disk is awake"),
        "{log}"
    );
    let again = run(&engine, UNLOCK, &repo, None, Value::Null).await;
    assert!(!again.with_log()["log"].to_string().contains("Waking"));
}

/// A replica on another storage with Wake-on-LAN: that storage is woken before the copy.
#[tokio::test]
async fn wakes_the_storage_of_a_replica() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, repo, plan) = setup(dir.path()).await;
    let store = Arc::clone(&engine.store);
    let nas = local_storage(&store, dir.path(), "nas").await;
    let mut data = serde_json::to_value(store.config().storage(&nas).unwrap()).unwrap();
    data["wake_mac"] = json!("02:00:00:00:00:02");
    data["wake_broadcast"] = json!("127.0.0.1");
    data["wake_wait"] = json!(10);
    store.save_storage(Some(&nas), &data).await.unwrap();
    let mut document = serde_json::to_value(store.config().plan(&plan).unwrap()).unwrap();
    document["replicas"] = json!([{"storage": nas, "path": "copy"}]);
    store.save_plan(Some(&plan), &document).await.unwrap();
    let op = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await;
    let log = op.with_log()["log"].to_string();
    let (waking, copying) = (log.find("Waking nas (02:00:00:00:00:02)"), log.find("Copying to"));
    assert!(waking.is_some() && waking < copying, "{log}");
    assert!(!log.contains("Waking disk"), "{log}");
}

/// A folder of a plan that is a link: restic saves the link, and nothing of what it leads to. The
/// backup says so with a warning, unless the plan has that too.
#[tokio::test]
async fn a_folder_that_is_a_link_is_told() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, repo, plan) = setup(dir.path()).await;
    let at = |name: &str| dir.path().join("data").join(name).to_string_lossy().into_owned();
    std::fs::create_dir_all(at("disk/films")).unwrap();
    std::os::unix::fs::symlink(at("disk/films"), at("films")).unwrap();
    let mut document = serde_json::to_value(engine.store.config().plan(&plan).unwrap()).unwrap();
    document["paths"] = json!([at("docs"), at("films")]);
    engine.store.save_plan(Some(&plan), &document).await.unwrap();
    let op = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await;
    let told = op.with_log();
    assert_eq!(
        (&told["status"], &told["error_code"]),
        (&json!(WARNING), &json!("paths_are_links")),
        "{told}"
    );
    let words = format!("{} is a link to {}, which is not backed up", at("films"), at("disk/films"));
    assert_eq!(told["error"], words);
    assert!(told["log"].to_string().contains(&words), "{told}");
    assert!(told["summary"]["snapshot_id"].is_string(), "backed up all the same: {told}");
    document["paths"] = json!([at("films"), at("disk")]);
    engine.store.save_plan(Some(&plan), &document).await.unwrap();
    let op = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await;
    assert_eq!(op.status(), SUCCESS, "what it leads to is in the plan: {:?}", op.with_log());
}

/// A plan made for some containers ends its backup with a warning when they keep something that no
/// plan backs up, and says what; the backup is made all the same. One made for none asks nobody.
#[tokio::test]
async fn looks_after_the_containers_of_a_plan() {
    use crate::containers::daemon::tests::Fake;
    use crate::containers::tests::told;
    use crate::containers::{Containers, Here, Sockets};
    let dir = tempfile::tempdir().unwrap();
    let (engine, repo, plan) = setup(dir.path()).await;
    let at = |name: &str| dir.path().join(name).to_string_lossy().into_owned();
    std::fs::create_dir_all(at("more")).unwrap();
    let (docs, more) = (at("data/docs"), at("more"));
    let known = [("volume", "docs", docs.as_str(), "/docs", true)];
    let fake = Fake::start(dir.path(), "docker.sock", json!([told('a', "app", "nginx", "", &known)]));
    engine.store.set_sockets(Sockets::of(&[("docker", &fake.socket)]));
    let disks = Arc::new(crate::disks::Watch::new(crate::disks::tests::paths_in(dir.path())));
    let looker = Containers::new(Arc::clone(&engine.store), disks, Here::Machine);
    engine.set_containers(Arc::new(looker));
    let op = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await;
    assert_eq!(op.status(), SUCCESS);
    assert!(fake.paths().is_empty(), "a plan made for no container");
    let mut document = serde_json::to_value(engine.store.config().plan(&plan).unwrap()).unwrap();
    document["containers"] = json!(["docker:app"]);
    engine.store.save_plan(Some(&plan), &document).await.unwrap();
    let op = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await;
    assert_eq!(op.status(), SUCCESS, "all it keeps is backed up: {:?}", op.with_log());
    fake.set(|answers| {
        let mounts = [known[0], ("bind", "", more.as_str(), "/more", true)];
        answers.list = json!([told('a', "app", "nginx", "", &mounts)]);
    });
    let op = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await;
    let told = op.with_log();
    let gap = format!("app keeps data in {more}, and no plan backs it up");
    assert_eq!(
        (&told["status"], &told["error_code"], &told["error"]),
        (&json!(WARNING), &json!("containers_uncovered"), &json!(gap))
    );
    assert!(told["log"].to_string().contains(&gap), "{told}");
    assert!(told["summary"]["snapshot_id"].is_string(), "backed up all the same: {told}");
    // Something worse of the same backup is what it says.
    document["paths"] = json!([docs, at("data/gone")]);
    engine.store.save_plan(Some(&plan), &document).await.unwrap();
    let op = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await;
    let told = op.with_log();
    assert_eq!(told["error_code"], "backup_incomplete");
    assert!(told["log"].to_string().contains(&gap), "{told}");
    // Looked at before the plan's own hook, which may take them away (docker compose down).
    let hooks = dir.path().join("hooks");
    std::fs::set_permissions(&hooks, std::fs::Permissions::from_mode(0o755)).unwrap();
    program(&hooks.join("down.sh"), &format!("#!/bin/sh\nrm {}\n", fake.socket.display()));
    document["paths"] = json!([docs]);
    document["excludes"] = json!([more]);
    document["hooks"] = json!({"before": "down.sh"});
    engine.store.save_plan(Some(&plan), &document).await.unwrap();
    let op = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await;
    assert_eq!(op.status(), SUCCESS, "{:?}", op.with_log());
    assert!(!fake.socket.exists());
}

/// In a container where nothing was mounted for them, a repository and its copy go away with the next update: each
/// backup says so. A restore there is refused, unless it was asked so.
#[tokio::test]
async fn what_stays_inside_the_container_is_told() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, repo, plan) = setup(dir.path()).await;
    let paths = crate::disks::tests::paths_in(dir.path());
    let mountinfo = paths.mountinfo.clone();
    engine.set_disks(Arc::new(crate::disks::Watch::new(crate::disks::Paths {
        contained: true,
        ..paths
    })));
    let base = std::fs::canonicalize(dir.path()).unwrap();
    let at = |name: &str| base.join(name).to_string_lossy().into_owned();
    let mount = |mounts: &[(&str, &str, &str)]| std::fs::write(&mountinfo, mounted_now(mounts)).unwrap();
    let place = engine.store.config().repo(&repo).unwrap().url.clone();
    let (data, new) = (at("data"), at("restore"));
    let given = [(data.as_str(), "ext4", "/dev/sda1"), (new.as_str(), "ext4", "/dev/sda1")];
    let ran = async |kind: &str, plan: Option<&str>, params: Value| {
        let told = run(&engine, kind, &repo, plan, params).await.with_log();
        let text = |name: &str| told[name].as_str().unwrap_or_default().to_string();
        (text("error_code"), text("error"), told["log"].to_string())
    };
    mount(&given);
    let (code, error, log) = ran(BACKUP, Some(&plan), Value::Null).await;
    let words = format!("Inside the container, to go away with it: {place}");
    assert_eq!((code.as_str(), &error), ("repo_inside", &words), "{log}");
    assert!(
        log.contains(&words) && log.contains("Retention: "),
        "its retention is applied: {log}"
    );
    // Mounted, and on a machine, it says nothing.
    mount(&[given[0], given[1], (&place, "ext4", "/dev/sda1")]);
    assert_eq!(ran(BACKUP, Some(&plan), Value::Null).await.0, "");
    // Restored where nothing is mounted: out of sight, and gone with the container.
    let back = json!({"snapshot": "latest", "paths": [at("data/docs")], "into": "new", "root": new, "name": "back"});
    mount(&given[..1]);
    let (code, error, _) = ran(RESTORE, None, back.clone()).await;
    assert_eq!(
        (code.as_str(), error),
        ("restore_inside", format!("{new} is inside the container"))
    );
    assert!(!base.join("restore/back").exists(), "nothing is made");
    let mut asked = back.clone();
    asked["without_disk"] = json!(true);
    let (code, _, log) = ran(RESTORE, None, asked).await;
    assert!(
        code.is_empty() && log.contains("is inside the container: written there all the same, as asked"),
        "{log}"
    );
    let mut again = back;
    again["name"] = json!("again");
    mount(&given);
    assert_eq!(ran(RESTORE, None, again).await.0, "");
}

/// A copy of the machine that goes on beside it backs up the same plan in the same repository, and in its copy: with files
/// of long ago, or none, its snapshots would take the place of the good ones. The retention waits, in both, until
/// they are deleted or somebody saves the plan; and nothing is said of what was there before the plan was.
#[tokio::test]
async fn a_copy_of_the_machine_takes_no_place() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, repo, plan) = setup(dir.path()).await;
    let file = dir.path().join("data/docs/a.txt");
    let place = PathBuf::from(engine.store.config().repo(&repo).unwrap().url.clone()).join("repo.json");
    // Without those of the configuration, that QuickRest keeps there too.
    let held = || {
        let told: Value = serde_json::from_str(&std::fs::read_to_string(&place).unwrap()).unwrap();
        let of_it = |one: &&Value| one["tags"].to_string().contains(&format!("qr-plan-{plan}"));
        let hosts = told["snapshots"].as_array().unwrap().iter().filter(of_it);
        hosts
            .map(|one| one["hostname"].as_str().unwrap().to_string())
            .collect::<Vec<_>>()
    };
    let backup = async |engine: &Arc<Engine>| {
        let told = run(engine, BACKUP, &repo, Some(&plan), Value::Null).await.with_log();
        let text = |name: &str| told[name].as_str().unwrap_or_default().to_string();
        (text("error_code"), text("error"), told["log"].to_string())
    };
    for _ in 0..3 {
        assert_eq!(backup(&engine).await.0, "");
    }
    assert_eq!(held(), ["testhost", "testhost"], "as many as the retention keeps");
    // The copy: its configuration and its keys, and a history of its own from now on.
    let copy = tempfile::tempdir().unwrap();
    for name in ["config.json", "secrets.json"] {
        std::fs::copy(engine.store.dir().join(name), copy.path().join(name)).unwrap();
    }
    let store = crate::store::tests::store_with(copy.path(), engine.store.roots.clone());
    let (restic, _) = fake_restic(copy.path());
    let logs = LogBuffer::new(100, false);
    let clone = Engine::new(
        Arc::new(store),
        Arc::new(restic),
        logs,
        "clone",
        copy.path().join("tmp"),
        false,
    );
    std::fs::write(&file, "older").unwrap();
    assert_eq!(backup(&clone).await.0, "", "it has no snapshot of its own to compare with");
    std::fs::write(&file, "hello").unwrap();
    let good = held().iter().filter(|host| *host == "testhost").count();
    for more in 1..=2 {
        let (code, error, log) = backup(&engine).await;
        assert_eq!(code, "made_elsewhere", "{log}");
        assert!(
            error.contains(" not made here, the last one on ") && error.ends_with(" by clone"),
            "{error}"
        );
        assert!(
            log.contains("Not made here: ") && log.contains("Retention not applied: "),
            "{log}"
        );
        assert_eq!(held().iter().filter(|host| *host == "testhost").count(), good + more);
        assert_eq!(backup(&clone).await.0, "made_elsewhere", "the copy is told too");
    }
    // Also when somebody asks for the retention.
    let asked = run(&engine, FORGET, &repo, Some(&plan), Value::Null).await;
    assert_eq!(asked.error_code().as_deref(), Some("made_elsewhere"));
    // Deleted, they are no more in the way.
    let mut told: Value = serde_json::from_str(&std::fs::read_to_string(&place).unwrap()).unwrap();
    let all = told["snapshots"].as_array().unwrap().clone();
    let own: Vec<Value> = all.iter().filter(|one| one["hostname"] == "testhost").cloned().collect();
    told["snapshots"] = json!(own);
    std::fs::write(&place, told.to_string()).unwrap();
    assert_eq!(backup(&engine).await.0, "");
    assert_eq!(held().len(), 2);
    // Or they stay, once somebody saves the plan: from then on one more is told again.
    assert_eq!(backup(&clone).await.0, "made_elsewhere");
    assert_eq!(backup(&engine).await.0, "made_elsewhere");
    engine.accept_elsewhere(&plan).await;
    assert_eq!(backup(&engine).await.0, "");
    assert_eq!(held().len(), 2);
    assert_eq!(backup(&clone).await.0, "made_elsewhere");
    // Saved for something else, before the retention has seen it: nobody has said that it may stay.
    engine.accept_elsewhere(&plan).await;
    assert_eq!(backup(&engine).await.0, "made_elsewhere");
}

/// What a plan made here is its own, also when it does not know it by its ID, or has forgotten it: snapshots that were
/// repaired, those made by another program and taken for the plan's, the one of a backup whose end was lost on the way,
/// and all that was made since the day that the history, or the whole machine, is brought back to.
#[tokio::test]
async fn what_was_made_here_is_its_own() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, repo, plan) = setup(dir.path()).await;
    let place = PathBuf::from(engine.store.config().repo(&repo).unwrap().url.clone()).join("repo.json");
    let mut document = serde_json::to_value(engine.store.config().plan(&plan).unwrap()).unwrap();
    document["retries"] = json!(0);
    engine.store.save_plan(Some(&plan), &document).await.unwrap();
    let of_it = |one: &Value| one["tags"].to_string().contains(&format!("qr-plan-{plan}"));
    // Change the snapshots in the repository, as somebody does beside QuickRest; how many the plan has now.
    let change = |how: &dyn Fn(&mut Vec<Value>)| {
        let mut told: Value = serde_json::from_str(&std::fs::read_to_string(&place).unwrap()).unwrap();
        how(told["snapshots"].as_array_mut().unwrap());
        std::fs::write(&place, told.to_string()).unwrap();
        told["snapshots"].as_array().unwrap().iter().filter(|one| of_it(one)).count()
    };
    let backup = async |engine: &Arc<Engine>| {
        let told = run(engine, BACKUP, &repo, Some(&plan), Value::Null).await.with_log();
        told["error_code"].as_str().unwrap_or_default().to_string()
    };
    // Two are kept: none is lost, and none too many is there, when nobody else is thought of.
    let goes_on = async |engine: &Arc<Engine>, what: &str| {
        assert_eq!((backup(engine).await.as_str(), change(&|_| ())), ("", 2), "{what}");
    };
    for _ in 0..3 {
        assert_eq!(backup(&engine).await, "");
    }
    // Repaired after it was pinned: another ID, and that of the pinned one, which nobody wrote down.
    change(&|all| {
        for one in all.iter_mut().filter(|one| of_it(one)) {
            one["original"] = json!("b".repeat(64));
            one["id"] = json!(crate::random::choice(b"0123456789abcdef", 64));
        }
    });
    goes_on(&engine, "repaired").await;
    // By a script that went on beside the plan.
    change(&|all| {
        let mut one = all.last().unwrap().clone();
        one["id"] = json!(crate::random::choice(b"0123456789abcdef", 64));
        one["time"] = json!(jiff::Timestamp::now().to_string());
        one["tags"] = json!(["mine"]);
        all.push(one);
    });
    let taken = run(&engine, ADOPT, &repo, None, Value::Null).await;
    assert_eq!(taken.row().summary.unwrap()["adopted"], json!(1));
    goes_on(&engine, "adopted").await;
    // It is there, and the answer that said so was lost.
    std::fs::write(dir.path().join("answer-lost"), "").unwrap();
    assert_eq!(backup(&engine).await, "restic_failed");
    std::fs::remove_file(dir.path().join("answer-lost")).unwrap();
    assert_eq!(change(&|_| ()), 3);
    goes_on(&engine, "the answer was lost").await;
    // The history of an earlier hour is brought back.
    let (old, history) = (dir.path().join("old.db"), Arc::clone(&engine.history));
    let pause = || tokio::time::sleep(Duration::from_millis(400));
    engine.ran_here().await;
    history.copy_to(&old).unwrap();
    pause().await;
    for _ in 0..2 {
        assert_eq!(backup(&engine).await, "");
    }
    pause().await;
    history.restore_from(&old).unwrap();
    engine.history_replaced().await;
    goes_on(&engine, "an earlier history").await;
    // And the whole machine, as a snapshot of its disk has it.
    let machine = tempfile::tempdir().unwrap();
    engine.ran_here().await;
    for name in ["config.json", "secrets.json"] {
        std::fs::copy(engine.store.dir().join(name), machine.path().join(name)).unwrap();
    }
    history.copy_to(&machine.path().join(crate::consts::HISTORY_DB)).unwrap();
    pause().await;
    for _ in 0..2 {
        assert_eq!(backup(&engine).await, "");
    }
    pause().await;
    let store = crate::store::tests::store_with(machine.path(), engine.store.roots.clone());
    let (restic, _) = fake_restic(machine.path());
    let (logs, tmp) = (LogBuffer::new(100, false), machine.path().join("tmp"));
    let again = Engine::new(Arc::new(store), Arc::new(restic), logs, "testhost", tmp, false);
    goes_on(&again, "the machine of an earlier hour").await;
    // The other one goes on, and is somebody else from here on.
    assert_eq!(backup(&engine).await, "made_elsewhere");
    assert_eq!(backup(&again).await, "made_elsewhere");
}

/// The lines of a mountinfo: the root of the machine, and these (folder, kind, source).
fn mounted_now(mounts: &[(&str, &str, &str)]) -> String {
    let line = |(folder, kind, source): &(&str, &str, &str)| format!("40 1 8:1 / {folder} rw - {kind} {source} rw\n");
    let root = ("/", "ext4", "/dev/sda1");
    std::iter::once(&root).chain(mounts).map(line).collect()
}

/// A folder whose disk is not mounted is there, and empty: backed up so, it would take the place of
/// the good backups. It is left out, and the retention waits; with nothing else to back up there is
/// no backup at all. Not so for a folder that was emptied, nor for one that has another disk now.
#[tokio::test]
async fn a_disk_that_is_not_mounted_makes_no_empty_backup() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, repo, plan) = setup(dir.path()).await;
    let paths = crate::disks::tests::paths_in(dir.path());
    let (mountinfo, fstab) = (paths.mountinfo.clone(), paths.fstab.clone());
    engine.set_disks(Arc::new(crate::disks::Watch::new(paths)));
    let base = std::fs::canonicalize(dir.path().join("data")).unwrap();
    let at = |name: &str| base.join(name).to_string_lossy().into_owned();
    let fill = |name: &str, files: usize| {
        let _ = std::fs::remove_dir_all(at(name));
        std::fs::create_dir_all(at(name)).unwrap();
        for n in 0..files {
            std::fs::write(at(&format!("{name}/f{n}")), "x").unwrap();
        }
    };
    let mount = |mounts: &[(&str, &str, &str)]| std::fs::write(&mountinfo, mounted_now(mounts)).unwrap();
    let store = Arc::clone(&engine.store);
    let change = async |paths: Value, more: Value| {
        let mut document = serde_json::to_value(store.config().plan(&plan).unwrap()).unwrap();
        document["paths"] = paths;
        document.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        store.save_plan(Some(&plan), &document).await.unwrap();
    };
    let backup = async || {
        let told = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await.with_log();
        let code = told["error_code"].as_str().unwrap_or_default().to_string();
        (told["status"].as_str().unwrap().to_string(), code, told)
    };
    let (nas, share) = (at("nas"), "nas.lan:/films");
    fill("nas", 40);
    mount(&[(&nas, "nfs4", share)]);
    change(json!([nas]), json!({"retries": 0})).await;
    assert_eq!(backup().await.0, SUCCESS);

    // Not mounted that night: nothing is backed up, nothing is removed.
    fill("nas", 0);
    mount(&[]);
    let (status, code, told) = backup().await;
    assert_eq!((status.as_str(), code.as_str()), (FAILED, "paths_unmounted"), "{told}");
    let words = format!("{nas} is empty, and {share} is not mounted there, as it was at the last good backup");
    assert_eq!(told["error"], words);
    assert!(told["summary"]["snapshot_id"].is_null(), "{told}");
    // Nor the night after: what is remembered is the last good one.
    assert_eq!(backup().await.1, "paths_unmounted");

    // Beside another folder, which is backed up; the retention waits.
    change(json!([at("docs"), nas]), json!({})).await;
    let (status, code, told) = backup().await;
    assert_eq!((status.as_str(), code.as_str()), (WARNING, "part_unmounted"), "{told}");
    let log = told["log"].to_string();
    assert!(log.contains(&words) && log.contains("Retention not applied"), "{told}");
    assert!(
        told["summary"]["snapshot_id"].is_string() && told["summary"]["forgot"].is_null(),
        "{told}"
    );
    // Back again.
    fill("nas", 41);
    mount(&[(&nas, "nfs4", share)]);
    let (status, _, told) = backup().await;
    assert_eq!(status, SUCCESS, "{told}");
    assert!(told["summary"]["forgot"].is_u64(), "the retention goes on: {told}");

    // Emptied by hand, with its disk there: that is what it is now. And its disk may go: nothing of
    // it is lost.
    fill("nas", 0);
    assert_eq!(backup().await.0, SUCCESS);
    mount(&[]);
    assert_eq!(backup().await.0, SUCCESS);
    mount(&[(&nas, "nfs4", share)]);
    // On a disk inside a folder of the plan.
    fill("nas", 40);
    change(json!([base]), json!({})).await;
    assert_eq!(backup().await.0, SUCCESS);
    fill("nas", 0);
    mount(&[]);
    let (status, code, told) = backup().await;
    assert_eq!((status.as_str(), code.as_str()), (WARNING, "part_unmounted"), "{told}");
    // Left out by its path or by its name: nobody is told; but of one that is taken back.
    for (excludes, status) in [
        (json!([format!("{}/*", base.display()), format!("!{nas}")]), WARNING),
        (json!(["nas"]), SUCCESS),
        (json!([nas]), SUCCESS),
    ] {
        fill("nas", 40);
        mount(&[(&nas, "nfs4", share)]);
        change(json!([base]), json!({"excludes": []})).await;
        assert_eq!(backup().await.0, SUCCESS);
        fill("nas", 0);
        mount(&[]);
        change(json!([base]), json!({"excludes": excludes})).await;
        assert_eq!(backup().await.0, status, "{excludes}");
    }

    // The first time, as fstab says; not of a disk that is mounted when needed, or may be away.
    change(json!([nas]), json!({"excludes": []})).await;
    for option in ["noauto", "nofail"] {
        std::fs::write(&fstab, format!("# disks\nUUID=aa-bb {nas} ext4 defaults,{option} 0 2\n")).unwrap();
        assert_eq!(backup().await.1, "no_files", "{option}");
    }
    std::fs::write(&fstab, format!("UUID=aa-bb {nas} ext4 defaults 0 2\n")).unwrap();
    let (_, code, told) = backup().await;
    assert_eq!(code, "paths_unmounted", "{told}");
    assert_eq!(
        told["error"],
        format!("{nas} is empty, and UUID=aa-bb is not mounted there, as fstab wants it")
    );
    // Mounted, and empty: so it is.
    mount(&[(&nas, "ext4", "/dev/sdq1")]);
    assert_eq!(backup().await.1, "no_files");
}

/// What an operation says of a folder that does not answer.
fn not_answering(folder: impl std::fmt::Display) -> String {
    format!("{folder} does not answer: a share whose server is off, perhaps")
}

/// A share that is mounted, and whose server is off: whoever looks into it waits for ever, as nobody does here (the
/// test fails then, at the end of Silence). What is on it is left out and told, a folder of the plan as one that is
/// mounted in another of them, and the retention waits; with nothing else to back up there is no backup, and it is
/// tried again. Not a word of one that the plan leaves out by itself.
#[tokio::test]
async fn a_share_whose_server_is_off_holds_no_backup_up() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, repo, plan) = setup(dir.path()).await;
    let paths = crate::disks::tests::paths_in(dir.path());
    let base = std::fs::canonicalize(dir.path().join("data")).unwrap();
    let at = |name: &str| base.join(name).to_string_lossy().into_owned();
    std::fs::create_dir_all(at("nas/films")).unwrap();
    std::fs::write(at("nas/films/a.mkv"), "x").unwrap();
    std::fs::write(&paths.mountinfo, mounted_now(&[(&at("nas"), "nfs4", "nas.lan:/films")])).unwrap();
    engine.set_disks(Arc::new(crate::disks::Watch::new(paths)));
    // The fake restic leaves out what it is told to.
    std::fs::write(dir.path().join("leaves-out"), "").unwrap();
    let store = Arc::clone(&engine.store);
    let change = async |paths: Value, more: Value| {
        let mut document = serde_json::to_value(store.config().plan(&plan).unwrap()).unwrap();
        document["paths"] = paths;
        document.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        store.save_plan(Some(&plan), &document).await.unwrap();
    };
    let backup = async || run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await.with_log();
    let films = |told: &Value| {
        let id = told["summary"]["snapshot_id"].as_str().unwrap();
        let data = std::fs::read_dir(dir.path().join("repos/disk/main/data")).unwrap().flatten();
        let made = data
            .map(|one| one.path())
            .find(|one| one.file_name().unwrap().to_string_lossy().starts_with(id));
        made.unwrap().join(at("nas/films/a.mkv").trim_start_matches('/')).exists()
    };
    let words = |folder: &str| not_answering(at(folder));
    // While it answers all is as ever.
    change(json!([at("docs"), at("nas/films")]), json!({"retries": 0})).await;
    let whole = backup().await;
    assert_eq!((&whole["status"], films(&whole)), (&json!(SUCCESS), true), "{whole}");

    let silence = crate::alive::tests::Silence::of(&base.join("nas"));
    // A folder of the plan, then one that is mounted inside another of its folders.
    for (folders, folder) in [(json!([at("docs"), at("nas/films")]), "nas/films"), (json!([base]), "nas")] {
        change(folders, json!({})).await;
        let told = backup().await;
        assert_eq!(
            (&told["status"], &told["error_code"]),
            (&json!(WARNING), &json!("part_silent")),
            "{told}"
        );
        assert_eq!(told["error"], words(folder));
        assert!(!films(&told) && told["summary"]["forgot"].is_null(), "{told}");
        assert_eq!(
            (&told["summary"]["lacks"], &told["summary"]["missing_paths"]),
            (&json!(true), &Value::Null)
        );
        assert!(told["log"].to_string().contains("Retention not applied"), "{told}");
        assert!(engine.retention_waits(&plan).await);
    }
    // The whole machine but what is on that share, by name or as another filesystem: nothing is missing.
    for (more, what) in [
        (json!({"excludes": [at("nas")]}), "by its path"),
        (json!({"excludes": ["nas"]}), "by its name"),
        (json!({"excludes": [], "one_file_system": true}), "as another filesystem"),
    ] {
        change(json!([base]), more).await;
        let told = backup().await;
        // The fake restic knows no pattern without a path: the real one does.
        let left_out = !films(&told) || what == "by its name";
        assert_eq!((&told["status"], left_out), (&json!(SUCCESS), true), "{what}: {told}");
    }
    // Nothing else to back up: no backup, and one that is tried again, for the server may be back.
    change(json!([at("nas/films"), at("nas")]), json!({"one_file_system": false})).await;
    let told = backup().await;
    let both = format!(
        "{}, {} do not answer: a share whose server is off, perhaps",
        at("nas/films"),
        at("nas")
    );
    assert_eq!(
        (&told["status"], &told["error_code"]),
        (&json!(FAILED), &json!("folder_silent")),
        "{told}"
    );
    assert_eq!(told["error"], both);
    assert!(told["summary"]["snapshot_id"].is_null(), "{told}");
    change(json!([at("nas/films")]), json!({"retries": 1, "retry_delay": 1})).await;
    let op = engine
        .submit(BACKUP, &repo, Some(&plan), "manual", Value::Null)
        .await
        .unwrap();
    let waits = async {
        while lock(&op.state).progress.get("retry_at").is_none() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(10), waits)
        .await
        .expect("tried again");
    engine.cancel(op.id).await;
    op.finished().await;
    // Its server is back.
    drop(silence);
    change(json!([at("docs"), at("nas/films")]), json!({"retries": 0})).await;
    let whole = backup().await;
    assert_eq!((&whole["status"], films(&whole)), (&json!(SUCCESS), true), "{whole}");
    assert!(whole["summary"]["forgot"].is_u64(), "the retention goes on: {whole}");
}

/// A restore that would write on a share whose server is off is refused, and names it: a folder of it, one that it is
/// mounted in, or any other. Not for one that the plan leaves out, of which nothing comes back. A restore test reads the
/// files back all the same, and compares those that are to be had.
#[tokio::test]
async fn a_restore_onto_a_share_whose_server_is_off() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, repo, plan) = setup(dir.path()).await;
    let paths = crate::disks::tests::paths_in(dir.path());
    let base = std::fs::canonicalize(dir.path().join("data")).unwrap();
    let at = |name: &str| base.join(name).to_string_lossy().into_owned();
    std::fs::create_dir_all(at("nas/films")).unwrap();
    std::fs::write(at("nas/films/a.mkv"), "x").unwrap();
    std::fs::write(&paths.mountinfo, mounted_now(&[(&at("nas"), "nfs4", "nas.lan:/films")])).unwrap();
    engine.set_disks(Arc::new(crate::disks::Watch::new(paths)));
    let store = Arc::clone(&engine.store);
    let excludes = async |excludes: Value| {
        let mut document = serde_json::to_value(store.config().plan(&plan).unwrap()).unwrap();
        (document["paths"], document["excludes"], document["retries"]) = (json!([base]), excludes, json!(0));
        store.save_plan(Some(&plan), &document).await.unwrap();
    };
    excludes(json!([])).await;
    let made = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await;
    assert_eq!(made.status(), SUCCESS, "{:?}", made.with_log());
    let snapshot = made.row().summary.unwrap()["snapshot_id"].clone();
    let compared = async || {
        let told = run(&engine, VERIFY, &repo, None, Value::Null).await.with_log();
        assert_eq!(told["status"], SUCCESS, "{told}");
        (told["summary"]["files"].clone(), told["summary"]["compared"].clone())
    };
    assert_eq!(compared().await, (json!(2), json!(2)));
    let restore = async |paths: Value, more: Value| {
        let mut asked = json!({"snapshot": snapshot, "paths": paths});
        asked.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        let told = run(&engine, RESTORE, &repo, None, asked).await.with_log();
        let text = |key: &str| told[key].as_str().unwrap_or_default().to_string();
        (text("status"), text("error_code"), text("error"))
    };
    let refused = |folder: &str| (FAILED.to_string(), "folder_silent".to_string(), not_answering(at(folder)));
    let silence = crate::alive::tests::Silence::of(&base.join("nas"));
    let in_place = json!({"into": "in_place", "existing": "keep"});
    assert_eq!(
        restore(json!([at("nas/films")]), in_place.clone()).await,
        refused("nas/films")
    );
    assert_eq!(restore(json!([base]), in_place.clone()).await, refused("nas"));
    let folder = json!({"into": "folder", "folder": at("nas"), "existing": "keep"});
    assert_eq!(restore(json!([at("docs")]), folder).await, refused("nas"));
    let done = (SUCCESS.to_string(), String::new(), String::new());
    assert_eq!(restore(json!([at("docs")]), in_place.clone()).await, done);
    assert_eq!(compared().await, (json!(2), json!(1)));
    let whole = store.config().plan(&plan).cloned().unwrap();
    let paths = vec![at("nas/films")];
    assert!(!engine.nothing_there(&Plan { paths, ..whole }).await, "nobody can tell");
    excludes(json!([at("nas")])).await;
    let whole = store.config().plan(&plan).cloned().unwrap();
    let asked = crate::restoring::Request::parse(
        &json!({"snapshot": snapshot, "paths": [base], "into": "in_place", "existing": "keep"}),
    )
    .unwrap();
    assert_eq!(engine.written_by(&asked, Some(&whole)).await, [base.to_string_lossy()]);
    drop(silence);
}

/// The folders that QuickRest works in may be on such a share too, STAGING_DIR and DOWNLOADS_DIR: what needs them says
/// so, and nothing else waits.
#[tokio::test]
async fn working_folders_that_do_not_answer() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, repo, plan) = setup(dir.path()).await;
    let (staging, downloads) = (dir.path().join("nas/staging"), dir.path().join("nas/downloads"));
    let cloud = json!({"name": "Cloud", "kind": "rclone", "rclone_type": "webdav", "options": {"url": "https://x"}});
    let cloud = engine.store.save_storage(None, &cloud).await.unwrap().id;
    let near = engine.store.config().storages[0].id.clone();
    let more = json!({"source": cloud, "source_path": "Photos", "retries": 0});
    let copied = plan_on(&engine.store, dir.path(), &near, "photos", more).await.id;
    engine.set_sources(Arc::new(fake_rclone_reading(dir.path(), dir.path())), staging.clone());
    let archives = Arc::new(crate::archives::Archives::new(downloads.clone()));
    engine.set_archives(Arc::clone(&archives));
    let made = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await;
    assert_eq!(made.status(), SUCCESS, "{:?}", made.with_log());
    // Its server goes off once the copy is there, while restic reads it.
    std::fs::create_dir(dir.path().join("Photos")).unwrap();
    std::fs::write(dir.path().join("Photos/b.jpg"), "x").unwrap();
    let target = engine.store.target(engine.store.config().repo(&copied).unwrap(), None);
    let (args, stop) = (["init".to_string()], CancellationToken::new());
    let init = engine
        .restic
        .run(target.as_ref().unwrap(), &args, None, None, None, false, &stop);
    assert_eq!(init.await.unwrap().exit_code, 0);
    let paths = crate::disks::tests::paths_in(dir.path());
    let nas = std::fs::canonicalize(dir.path()).unwrap().join("nas");
    std::fs::write(
        &paths.mountinfo,
        mounted_now(&[(nas.to_str().unwrap(), "nfs4", "nas.lan:/x")]),
    )
    .unwrap();
    engine.set_disks(Arc::new(crate::disks::Watch::new(paths)));
    std::fs::write(dir.path().join("backup-waits"), "").unwrap();
    let op = engine.submit(BACKUP, &copied, Some(&copied), "manual", Value::Null).await;
    let op = op.unwrap();
    let reads = || {
        let state = lock(&op.state);
        state.phase == "backup" && !state.folders.is_empty()
    };
    until(reads).await;
    let silence = crate::alive::tests::Silence::of(&nas);
    let (_, told) = soon(&op).await;
    drop(silence);
    let copy = json!(not_answering(staging.join(&copied).display()));
    assert_eq!(
        (&told["error_code"], &told["error"]),
        (&json!("folder_silent"), &copy),
        "{told}"
    );
    std::fs::remove_file(dir.path().join("backup-waits")).unwrap();
    std::fs::remove_dir_all(&nas).unwrap();
    let silence = crate::alive::tests::Silence::of(&dir.path().join("nas"));
    let file = dir.path().join("data/docs/a.txt");
    let prepared = json!({"snapshot": "latest", "path": file, "archive": "", "by": "anna"});
    for (kind, repo, of, params, folder) in [
        (BACKUP, &copied, Some(copied.as_str()), Value::Null, &staging),
        (ARCHIVE, &repo, None, prepared, &downloads),
    ] {
        let told = run(&engine, kind, repo, of, params).await.with_log();
        assert_eq!(
            (&told["error_code"], &told["error"]),
            (&json!("folder_silent"), &json!(not_answering(folder.display()))),
            "{told}"
        );
    }
    engine.tidy_copies(Some(&copied)).await;
    // As at a start beside it: they are read when the folder is there again.
    archives.is_away();
    engine.expire_archives(history::now() + 1e6).await;
    drop(silence);
    assert!(!staging.exists() && !downloads.exists(), "nobody made them");
}

/// A repository on a share whose server is off: each operation on it says so instead of waiting for ever, and none looks
/// into it; one that is cancelled meanwhile ends at once. Those on another disk go on.
#[tokio::test]
async fn a_repository_that_does_not_answer() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, repo, plan) = setup(dir.path()).await;
    let paths = crate::disks::tests::paths_in(dir.path());
    let folder = std::fs::canonicalize(dir.path()).unwrap().join("repos/disk");
    let share = mounted_now(&[(folder.to_str().unwrap(), "nfs4", "nas.lan:/backups")]);
    std::fs::write(&paths.mountinfo, share).unwrap();
    engine.set_disks(Arc::new(crate::disks::Watch::new(paths)));
    let near = local_storage(&engine.store, dir.path(), "near").await;
    let other = plan_on(&engine.store, dir.path(), &near, "other", json!({})).await.id;
    let target = engine
        .store
        .target(engine.store.config().repo(&other).unwrap(), None)
        .unwrap();
    let stop = CancellationToken::new();
    let made = engine
        .restic
        .run(&target, &["init".into()], None, None, None, false, &stop)
        .await;
    assert_eq!(made.unwrap().exit_code, 0);
    let mut document = serde_json::to_value(engine.store.config().plan(&plan).unwrap()).unwrap();
    document["retries"] = json!(0);
    engine.store.save_plan(Some(&plan), &document).await.unwrap();
    let first = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await.with_log();
    let snapshot = first["summary"]["snapshot_id"].as_str().unwrap().to_string();
    let silence = crate::alive::tests::Silence::of(&folder);
    let restore =
        json!({"snapshot": snapshot, "paths": ["/"], "into": "new", "root": dir.path().join("restore"), "name": "x"});
    let all = [
        (BACKUP, Value::Null),
        (FORGET, Value::Null),
        (PRUNE, Value::Null),
        (CHECK, Value::Null),
        (UNLOCK, Value::Null),
        (STATS, Value::Null),
        (VERIFY, Value::Null),
        (RESTORE, restore),
        (PIN, json!({"snapshot": snapshot, "pinned": true})),
        (COMMAND, json!({"args": ["snapshots"]})),
    ];
    for (kind, params) in all {
        let of_plan = [BACKUP, FORGET].contains(&kind).then_some(plan.as_str());
        let ended = tokio::time::timeout(Duration::from_secs(10), run(&engine, kind, &repo, of_plan, params));
        let told = ended.await.unwrap_or_else(|_| panic!("{kind} ends")).with_log();
        assert_eq!(
            (&told["status"], &told["error_code"]),
            (&json!(FAILED), &json!("folder_silent")),
            "{kind}: {told}"
        );
        assert_eq!(told["error"], not_answering(folder.join("main").display()), "{kind}");
    }
    // Who cancels does not wait for the answer, or it would have failed before; nor do the others.
    let op = engine.submit(CHECK, &repo, None, "manual", Value::Null).await.unwrap();
    engine.cancel(op.id).await;
    assert_eq!(op.status(), CANCELLED);
    let told = run(&engine, BACKUP, &other, Some(&other), Value::Null).await.with_log();
    assert_eq!(told["status"], SUCCESS, "{told}");
    // With a copy there the backup is made, and says what the copy lacks.
    let mut document = serde_json::to_value(engine.store.config().plan(&other).unwrap()).unwrap();
    let far = engine.store.config().repo(&repo).unwrap().storage.clone();
    document["replicas"] = json!([{"storage": far, "path": "copy"}]);
    engine.store.save_plan(Some(&other), &document).await.unwrap();
    let told = run(&engine, BACKUP, &other, Some(&other), Value::Null).await.with_log();
    let words = not_answering(folder.join("copy").display());
    assert_eq!(
        (&told["status"], &told["error_code"], &told["error"]),
        (&json!(WARNING), &json!("replica_failed"), &json!(words)),
        "{told}"
    );
    assert!(
        told["summary"]["snapshot_id"].is_string() && told["log"].to_string().contains(&words),
        "{told}"
    );
    drop(silence);
    assert_eq!(run(&engine, CHECK, &repo, None, Value::Null).await.status(), SUCCESS);
}

/// A disk that is not mounted, with something in its folder all the same: written meanwhile, or an
/// older copy that was under it, as many files as they are. It is told, and the older backups stay.
/// Another disk at the same point is only another disk, unless it has far fewer files.
#[tokio::test]
async fn what_is_under_a_disk_is_told() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, repo, plan) = setup(dir.path()).await;
    let paths = crate::disks::tests::paths_in(dir.path());
    let mountinfo = paths.mountinfo.clone();
    engine.set_disks(Arc::new(crate::disks::Watch::new(paths)));
    let docs = std::fs::canonicalize(dir.path().join("data/docs")).unwrap();
    let docs = docs.to_string_lossy().into_owned();
    let on = |source: &str| std::fs::write(&mountinfo, mounted_now(&[(&docs, "ext4", source)])).unwrap();
    let fill = |files: usize| {
        std::fs::remove_dir_all(&docs).unwrap();
        std::fs::create_dir(&docs).unwrap();
        for n in 0..files {
            std::fs::write(format!("{docs}/f{n}"), "x").unwrap();
        }
    };
    let backup = async || {
        let told = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await.with_log();
        (told["error_code"].as_str().unwrap_or_default().to_string(), told)
    };
    on("/dev/sdb1");
    fill(40);
    assert_eq!(backup().await.0, "");
    on("/dev/sdc1");
    fill(30);
    assert_eq!(backup().await.0, "", "another disk, with what it had");
    on("/dev/sdd1");
    fill(3);
    let (code, told) = backup().await;
    assert_eq!(code, "other_disk", "{told}");
    let words = format!("{docs} is on another disk than at the last good backup, and there are 3 files where there were 30");
    assert_eq!(told["error"], words);
    // Not mounted: as many files as before, but from under it.
    std::fs::write(&mountinfo, mounted_now(&[])).unwrap();
    fill(30);
    for _ in 0..2 {
        let (code, told) = backup().await;
        assert_eq!(code, "other_disk", "{told}");
        assert!(told["log"].to_string().contains("Retention not applied"), "{told}");
        assert!(told["summary"]["snapshot_id"].is_string(), "{told}");
        let words = format!("{docs} is not empty, and /dev/sdc1 is not mounted there, as it was at the last good backup");
        assert_eq!(told["error"], words);
    }
    // Saved again by somebody, it is as it is now; and a disk of its own then is no matter.
    engine.accept_stands(&plan).await;
    assert_eq!(backup().await.0, "");
    on("/dev/sde1");
    assert_eq!(backup().await.0, "");
    // In a container the point is always there: with a share in the place of a disk, or the other way.
    on("nas.lan:/docs");
    assert_eq!(backup().await.0, "other_disk");
}

/// A plan that had files and has none, on the same disk: emptied by a mistake, or by an exclusion that
/// takes all. It is told, and the older backups stay, until somebody saves the plan so.
#[tokio::test]
async fn a_plan_left_without_files_is_told() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, repo, plan) = setup(dir.path()).await;
    engine.set_disks(Arc::new(crate::disks::Watch::new(crate::disks::tests::paths_in(dir.path()))));
    let file = dir.path().join("data/docs/a.txt");
    let backup = async || {
        let told = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await.with_log();
        (told["error_code"].as_str().unwrap_or_default().to_string(), told)
    };
    // One that never had any, as where a folder was mounted by a name with a slip: until it has, or somebody saves
    // the plan so; with other folders it is told anew.
    std::fs::remove_file(&file).unwrap();
    for others in [false, true] {
        for _ in 0..2 {
            let (code, told) = backup().await;
            assert_eq!((code.as_str(), &told["status"]), ("never_files", &json!(WARNING)), "{told}");
            assert_eq!(told["error"], "there is no file to back up, and there never was one");
        }
        engine.accept_stands(&plan).await;
        if others {
            engine.other_files(&plan).await;
        }
        let expected = if others { "never_files" } else { "" };
        for _ in 0..2 {
            assert_eq!(backup().await.0, expected);
        }
        engine.other_files(&plan).await;
    }
    std::fs::write(&file, "hello").unwrap();
    assert_eq!(backup().await.0, "");
    std::fs::remove_file(&file).unwrap();
    for _ in 0..2 {
        let (code, told) = backup().await;
        assert_eq!((code.as_str(), &told["status"]), ("no_files", &json!(WARNING)), "{told}");
        assert_eq!(
            told["error"],
            "there is no file to back up, where there was 1 at the last good backup"
        );
        assert!(told["log"].to_string().contains("Retention not applied"), "{told}");
    }
    engine.accept_stands(&plan).await;
    assert_eq!(backup().await.0, "");
    // One that was not whole takes nothing away from what the next is compared with.
    let stood = || engine.history.get_meta(&format!("stood:{plan}")).unwrap().unwrap();
    for text in ["hello", "more"] {
        std::fs::write(dir.path().join(format!("data/docs/{text}.txt")), text).unwrap();
    }
    assert_eq!(backup().await.0, "");
    assert!(stood().contains("\"files\":2"), "{}", stood());
    let mut document = serde_json::to_value(engine.store.config().plan(&plan).unwrap()).unwrap();
    document["paths"] = json!([dir.path().join("data/docs"), dir.path().join("data/gone")]);
    engine.store.save_plan(Some(&plan), &document).await.unwrap();
    std::fs::remove_file(dir.path().join("data/docs/more.txt")).unwrap();
    assert_eq!(backup().await.0, "backup_incomplete");
    assert!(stood().contains("\"files\":2"), "{}", stood());
}

/// On a machine where the configuration was brought back nothing is remembered of the backups, and the
/// folders may be empty still. The repository says how many files there were: a backup with far fewer is
/// told each night, and the older ones stay, until the files are back or somebody saves the plan so.
#[tokio::test]
async fn a_backup_made_before_the_files_are_back_takes_no_place() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, repo, plan) = setup(dir.path()).await;
    engine.set_disks(Arc::new(crate::disks::Watch::new(crate::disks::tests::paths_in(dir.path()))));
    let docs = dir.path().join("data/docs");
    let fill = |files: usize| {
        std::fs::remove_dir_all(&docs).unwrap();
        std::fs::create_dir(&docs).unwrap();
        for n in 0..files {
            std::fs::write(docs.join(format!("f{n}")), "x").unwrap();
        }
    };
    let backup = async || {
        let told = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await.with_log();
        (told["error_code"].as_str().unwrap_or_default().to_string(), told)
    };
    let another_machine = || engine.history.delete_meta(&format!("stood:{plan}")).unwrap();
    let held = || {
        let folder = engine.store.config().repo(&repo).unwrap().url.clone();
        let text = std::fs::read_to_string(PathBuf::from(folder).join("repo.json")).unwrap();
        serde_json::from_str::<Value>(&text).unwrap()["snapshots"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|snapshot| snapshot["summary"]["total_files_processed"] == 30)
            .count()
    };
    fill(30);
    for _ in 0..3 {
        assert_eq!(backup().await.0, "");
    }
    assert_eq!(held(), 2, "as many as the retention keeps");
    // One of a machine with another name, older than the last: it is not what is compared with.
    fill(12);
    let (restic, _) = fake_restic(dir.path());
    let logs = LogBuffer::new(100, false);
    let older = Engine::new(
        Arc::clone(&engine.store),
        Arc::new(restic),
        logs,
        "older",
        dir.path().join("tmp"),
        false,
    );
    assert_eq!(run(&older, BACKUP, &repo, Some(&plan), Value::Null).await.status(), SUCCESS);
    fill(30);
    assert_eq!(backup().await.0, "");
    assert_eq!(held(), 1);
    another_machine();
    for (files, code) in [
        (0, "no_files"),
        (0, "no_files"),
        (3, "fewer_files"),
        (3, "fewer_files"),
        (14, "fewer_files"),
    ] {
        fill(files);
        let (found, told) = backup().await;
        assert_eq!((found.as_str(), &told["status"]), (code, &json!(WARNING)), "{files}: {told}");
        assert!(told["log"].to_string().contains("Retention not applied"), "{told}");
        let words = if files == 0 {
            "there is no file to back up, where there were 30 in the last backup that the repository has".to_string()
        } else {
            format!("there are {files} files where there were 30 in the last backup that the repository has")
        };
        assert_eq!(told["error"], words);
        assert_eq!(held(), 1, "the good one stays");
    }
    // They are back; and from then on fewer files on the same disk are what somebody did here.
    fill(20);
    assert_eq!(backup().await.0, "");
    fill(3);
    assert_eq!(backup().await.0, "");
    // Or somebody says that it is meant so.
    fill(30);
    assert_eq!(backup().await.0, "");
    another_machine();
    fill(3);
    assert_eq!(backup().await.0, "fewer_files");
    engine.accept_stands(&plan).await;
    assert_eq!(backup().await.0, "");
    // Or it was saved with other folders before the first backup here: what there was is no measure.
    fill(30);
    assert_eq!(backup().await.0, "");
    another_machine();
    engine.other_files(&plan).await;
    fill(3);
    assert_eq!(backup().await.0, "");
    // But not with something remembered, which says more.
    fill(30);
    assert_eq!(backup().await.0, "");
    engine.other_files(&plan).await;
    fill(0);
    assert_eq!(backup().await.0, "no_files");
    // A few files are too few to tell.
    another_machine();
    fill(1);
    assert_eq!(backup().await.0, "");
    // Set up again by its file the plan has another ID, and none of the snapshots is its own: those of the
    // same folders say how many files there were. Those of other folders say nothing.
    fill(30);
    assert_eq!(backup().await.0, "");
    let file = PathBuf::from(engine.store.config().repo(&repo).unwrap().url.clone()).join("repo.json");
    let of_another_plan = |folders: Option<Value>| {
        let mut told: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        let newest = told["snapshots"].as_array().unwrap().last().unwrap().clone();
        let mut newest = newest;
        newest["tags"] = json!(["qr-plan-otherpla"]);
        if let Some(folders) = folders {
            newest["paths"] = folders;
        }
        told["snapshots"] = json!([newest]);
        std::fs::write(&file, told.to_string()).unwrap();
        another_machine();
    };
    of_another_plan(None);
    fill(0);
    let (code, told) = backup().await;
    assert_eq!(code, "no_files", "{told}");
    fill(30);
    assert_eq!(backup().await.0, "");
    // With some of its own, a newer one of another plan is not what it is measured by.
    let mut told: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    let own = told["snapshots"].as_array().unwrap().last().unwrap().clone();
    let mut other = own.clone();
    other["id"] = json!("f".repeat(64));
    other["time"] = json!("2100-01-01T00:00:00+00:00");
    other["tags"] = json!(["qr-plan-otherpla"]);
    other["summary"]["total_files_processed"] = json!(12);
    told["snapshots"] = json!([own, other]);
    std::fs::write(&file, told.to_string()).unwrap();
    another_machine();
    fill(0);
    let (code, told) = backup().await;
    let said = told["error"].as_str().unwrap_or_default().to_string();
    assert!(code == "no_files" && said.contains("where there were 30"), "{told}");
    fill(30);
    assert_eq!(backup().await.0, "");
    of_another_plan(Some(json!(["/srv/elsewhere"])));
    fill(0);
    assert_eq!(backup().await.0, "never_files");
}

/// Files, and a folder, that cannot be read: each is named in the log once, in words, and the first with
/// the reason, which says too which folders of the plan are not there. Not for root, who reads them all.
#[tokio::test]
async fn what_cannot_be_read_is_named() {
    if nix::unistd::geteuid().is_root() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (engine, repo, plan) = setup(dir.path()).await;
    let docs = dir.path().join("data/docs");
    std::fs::create_dir(docs.join("inner")).unwrap();
    let closed = |name: &str, mode: u32| {
        std::fs::set_permissions(docs.join(name), std::fs::Permissions::from_mode(mode)).unwrap();
    };
    closed("a.txt", 0);
    let backup = async || run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await.with_log();
    let told = backup().await;
    let file = format!("Cannot read {}: permission denied", docs.join("a.txt").display());
    assert_eq!(
        (
            &told["status"],
            &told["error_code"],
            &told["error"],
            &told["summary"]["file_errors"]
        ),
        (&json!(WARNING), &json!("backup_incomplete"), &json!(file), &json!(1))
    );
    // With a folder of the plan that is not there, and a folder that cannot be read.
    closed("inner", 0);
    let gone: Vec<String> = (0..7)
        .map(|n| format!("{}/gone{n}", dir.path().join("data").display()))
        .collect();
    let mut document = serde_json::to_value(engine.store.config().plan(&plan).unwrap()).unwrap();
    document["paths"] = json!([vec![docs.to_string_lossy().into_owned()], gone.clone()].concat());
    engine.store.save_plan(Some(&plan), &document).await.unwrap();
    let told = backup().await;
    closed("inner", 0o755);
    let words = format!("Missing: {} (and 2 more). {file} (and 1 more)", gone[..5].join(", "));
    assert_eq!(told["error"], words, "{told}");
    assert_eq!(
        (&told["summary"]["file_errors"], &told["summary"]["missing_paths"]),
        (&json!(2), &json!(7))
    );
    let log: Vec<&str> = told["log"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
    let folder = format!("Cannot read {}: permission denied", docs.join("inner").display());
    for line in [&file, &folder] {
        assert_eq!(log.iter().filter(|said| *said == line).count(), 1, "{line}: {log:?}");
    }
    assert!(log.iter().all(|line| !line.starts_with('{')), "{log:?}");
    // Of many the first ones are named, and the others counted.
    closed("a.txt", 0o644);
    for n in 0..60 {
        std::fs::write(docs.join(format!("f{n}")), "x").unwrap();
        closed(&format!("f{n}"), 0);
    }
    let told = backup().await;
    let log: Vec<&str> = told["log"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
    assert_eq!(log.iter().filter(|line| line.starts_with("Cannot read /")).count(), 50);
    assert!(log.contains(&"Cannot read 10 more"), "{log:?}");
    assert_eq!(told["summary"]["file_errors"], 60);
}

/// A folder of a plan that is not there any more, as one inside a disk that is not mounted: the
/// others are backed up, with a warning, and the retention waits as long as an older backup has it.
/// One that no backup ever had holds nothing.
#[tokio::test]
async fn the_retention_waits_for_a_folder_that_is_gone() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, repo, plan) = setup(dir.path()).await;
    engine.set_disks(Arc::new(crate::disks::Watch::new(crate::disks::tests::paths_in(dir.path()))));
    let at = |name: &str| dir.path().join("data").join(name).to_string_lossy().into_owned();
    let fill = |name: &str| {
        std::fs::create_dir_all(at(name)).unwrap();
        std::fs::write(format!("{}/a.txt", at(name)), "x").unwrap();
    };
    let store = Arc::clone(&engine.store);
    let change = async |paths: Value| {
        let mut document = serde_json::to_value(store.config().plan(&plan).unwrap()).unwrap();
        document["paths"] = paths;
        document["retries"] = json!(0);
        store.save_plan(Some(&plan), &document).await.unwrap();
    };
    // The code, the snapshots removed (None: the retention waited) and the reason.
    let backup = async || {
        let told = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await.with_log();
        let waits = told["log"].to_string().contains("Retention not applied");
        let forgot = told["summary"]["forgot"].as_u64();
        assert_eq!(waits, forgot.is_none(), "{told}");
        // One that is not to go back to: the last good one is another.
        assert_eq!(told["summary"]["lacks"] == true, waits, "{told}");
        let good = engine.history.last_good(BACKUP, &plan).unwrap().unwrap();
        assert_eq!(json!(good.id) == told["id"], !waits, "{told}");
        let text = |name: &str| told[name].as_str().unwrap_or_default().to_string();
        (text("error_code"), forgot, text("error"))
    };
    let incomplete =
        |forgot: Option<u64>, name: &str| ("backup_incomplete".to_string(), forgot, format!("Missing: {}", at(name)));
    let fine = |forgot: u64| (String::new(), Some(forgot), String::new());
    fill("nas/photos");
    change(json!([at("docs"), at("nas/photos"), at("never")])).await;
    for forgot in [0, 0, 1] {
        assert_eq!(backup().await, incomplete(Some(forgot), "never"), "no backup ever had it");
    }
    change(json!([at("docs"), at("nas/photos")])).await;
    assert_eq!(backup().await, fine(1));
    std::fs::remove_dir_all(at("nas")).unwrap();
    for _ in 0..4 {
        assert_eq!(backup().await, incomplete(None, "nas/photos"));
    }
    let snapshots = async || {
        let target = engine.repo_known(&repo).unwrap().1;
        let of_plan = format!("--tag={}", store.config().plan(&plan).unwrap().tag());
        let listed = engine
            .restic
            .json(&target, &["snapshots", &of_plan], &CancellationToken::new())
            .await
            .unwrap();
        let listed = listed.as_array().unwrap().clone();
        let photos = json!(at("nas/photos"));
        let with = |one: &&Value| one["paths"].as_array().unwrap().contains(&photos);
        (listed.len(), listed.iter().filter(with).count())
    };
    // Not even for who asks for it, or for what a failed backup leaves.
    let retention = async || {
        let op = run(&engine, FORGET, &repo, Some(&plan), Value::Null).await;
        op.error_code().unwrap_or_default()
    };
    assert!(engine.retention_waits(&plan).await);
    assert_eq!(retention().await, "retention_waits");
    assert_eq!(snapshots().await, (6, 2), "the two that have it are still there");
    // Back again: the retention goes on by itself.
    fill("nas/photos");
    assert_eq!(backup().await, fine(5));
    assert!(!engine.retention_waits(&plan).await);
    assert_eq!(retention().await, "");
    // One inside a folder that the plan had, and one over a folder that it had: either is had.
    std::fs::remove_dir_all(at("nas")).unwrap();
    for (paths, waits) in [("nas", true), ("nas/photos/2025", true), ("nas2", false)] {
        change(json!([at("docs"), at(paths)])).await;
        assert_eq!(backup().await.1.is_none(), waits, "{paths}");
    }
    // Inside another folder of the plan, which every backup has: only by its own name.
    fill("docs/inner");
    change(json!([at("docs"), at("docs/never")])).await;
    assert!(backup().await.1.is_some());
    change(json!([at("docs"), at("docs/inner")])).await;
    assert_eq!(backup().await.0, "");
    std::fs::remove_dir_all(at("docs/inner")).unwrap();
    assert!(backup().await.1.is_none());
    // Out of the plan, it goes with the backups that had it.
    change(json!([at("docs")])).await;
    assert!(backup().await.1.is_some());
}

/// A folder that could be read at the last good backup, and cannot now: a disk pulled out without being
/// unmounted, whose point is still there. It is told, and the retention waits. So it does when some
/// files cannot be read and fewer than half of them are left, until somebody saves the plan so. Not
/// for root, who reads them all.
#[tokio::test]
async fn the_retention_waits_for_what_cannot_be_read() {
    if nix::unistd::geteuid().is_root() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (engine, repo, plan) = setup(dir.path()).await;
    let paths = crate::disks::tests::paths_in(dir.path());
    let mountinfo = paths.mountinfo.clone();
    engine.set_disks(Arc::new(crate::disks::Watch::new(paths)));
    let base = std::fs::canonicalize(dir.path().join("data")).unwrap();
    let at = |name: &str| base.join(name).to_string_lossy().into_owned();
    let fill = |name: &str, files: usize| {
        let _ = std::fs::remove_dir_all(at(name));
        std::fs::create_dir_all(at(name)).unwrap();
        for n in 0..files {
            std::fs::write(at(&format!("{name}/f{n}")), "x").unwrap();
        }
    };
    let mode = |name: &str, mode: u32| std::fs::set_permissions(at(name), std::fs::Permissions::from_mode(mode)).unwrap();
    let usb = at("usb");
    let mounted = |is: bool| {
        let mounts = [(usb.as_str(), "ext4", "/dev/sdq1")];
        std::fs::write(&mountinfo, mounted_now(if is { &mounts } else { &[] })).unwrap();
    };
    let store = Arc::clone(&engine.store);
    let change = async |paths: Value| {
        let mut document = serde_json::to_value(store.config().plan(&plan).unwrap()).unwrap();
        document["paths"] = paths;
        document["retries"] = json!(0);
        store.save_plan(Some(&plan), &document).await.unwrap();
        engine.accept_stands(&plan).await;
    };
    let backup = async || {
        let told = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await.with_log();
        let waits = told["log"].to_string().contains("Retention not applied");
        let text = |name: &str| told[name].as_str().unwrap_or_default().to_string();
        (text("error_code"), waits, text("error"))
    };
    let told = |code: &str, waits: bool, words: &str| (code.to_string(), waits, words.to_string());
    let cannot = |name: &str| format!("Cannot read {}: permission denied", at(name));
    mounted(true);
    fill("docs", 20);
    fill("usb", 20);
    // Never read until now: nothing is known of it.
    change(json!([at("docs"), usb])).await;
    mode("usb", 0);
    assert_eq!(backup().await, told("backup_incomplete", false, &cannot("usb")));
    // Unless it is the disk that fails: the older ones may have it, though nothing says so.
    let words = format!("{usb} cannot be read any more");
    std::fs::write(dir.path().join("disk-fails"), "").unwrap();
    assert_eq!(backup().await, told("backup_incomplete", true, &words));
    std::fs::remove_file(dir.path().join("disk-fails")).unwrap();
    // Read once, it is waited for; another file that cannot be read is no matter.
    mode("usb", 0o755);
    mode("docs/f1", 0);
    assert_eq!(backup().await, told("backup_incomplete", false, &cannot("docs/f1")));
    mode("usb", 0);
    for _ in 0..2 {
        assert_eq!(backup().await, told("backup_incomplete", true, &words));
        // To save the plan as it is does not put it right.
        engine.accept_stands(&plan).await;
    }
    mode("usb", 0o755);
    assert_eq!(backup().await, told("backup_incomplete", false, &cannot("docs/f1")));
    // Of a plan that no backup has whole, the disk that is not mounted is told all the same, and
    // before what is so every night.
    fill("usb", 0);
    mounted(false);
    let words = format!("{usb} is empty, and /dev/sdq1 is not mounted there, as it was at the last good backup");
    assert_eq!(backup().await, told("part_unmounted", true, &words));
    fill("usb", 20);
    mounted(true);
    assert!(!backup().await.1);
    // Fewer than half of the files, and some that cannot be read: a disk that fails.
    fill("docs", 0);
    fill("usb", 5);
    assert_eq!(
        backup().await,
        told("", false, ""),
        "5 of 39 are left, and all are read: somebody deleted them"
    );
    fill("docs", 20);
    fill("usb", 20);
    assert_eq!(backup().await.0, "");
    fill("docs", 1);
    fill("usb", 9);
    mode("docs/f0", 0);
    let words = "there are 9 files where there were 40 at the last good backup, and not all could be read";
    for _ in 0..2 {
        assert_eq!(backup().await, told("backup_incomplete", true, words));
    }
    // Saved so by somebody, it is so; the disk is still known.
    assert!(engine.retention_waits(&plan).await);
    engine.accept_stands(&plan).await;
    assert!(!engine.retention_waits(&plan).await);
    assert_eq!(backup().await, told("backup_incomplete", false, &cannot("docs/f0")));
    fill("usb", 0);
    mounted(false);
    assert_eq!(backup().await.0, "part_unmounted");
    engine.accept_stands(&plan).await;
    assert_eq!(backup().await.0, "part_unmounted", "a save does not mount it");
}

/// What is taken as it is, when a plan is saved after a warning, is what the warning was of: another
/// disk of the same plan, which goes the night after, is known all the same.
#[tokio::test]
async fn a_save_accepts_only_what_was_told() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, repo, plan) = setup(dir.path()).await;
    let paths = crate::disks::tests::paths_in(dir.path());
    let mountinfo = paths.mountinfo.clone();
    engine.set_disks(Arc::new(crate::disks::Watch::new(paths)));
    let base = std::fs::canonicalize(dir.path().join("data")).unwrap();
    let at = |name: &str| base.join(name).to_string_lossy().into_owned();
    let (one, other) = (at("one"), at("other"));
    let mount = |points: &[&str]| {
        let mounts: Vec<_> = points.iter().map(|point| (*point, "nfs4", "nas:/share")).collect();
        std::fs::write(&mountinfo, mounted_now(&mounts)).unwrap();
    };
    for folder in [&one, &other] {
        std::fs::create_dir_all(folder).unwrap();
        std::fs::write(format!("{folder}/a.txt"), "x").unwrap();
    }
    let mut document = serde_json::to_value(engine.store.config().plan(&plan).unwrap()).unwrap();
    document["paths"] = json!([one, other]);
    document["retries"] = json!(0);
    engine.store.save_plan(Some(&plan), &document).await.unwrap();
    let backup = async || {
        let told = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await.with_log();
        let text = |name: &str| told[name].as_str().unwrap_or_default().to_string();
        (text("error_code"), text("error"))
    };
    mount(&[&one, &other]);
    assert_eq!(backup().await.0, "");
    // The first one has something under it: told, and taken as it is.
    mount(&[&other]);
    let (code, words) = backup().await;
    assert_eq!(code, "other_disk");
    assert!(
        words.starts_with(&format!("{one} is not empty")) && !words.contains(&other),
        "{words}"
    );
    engine.accept_stands(&plan).await;
    // The other one goes.
    std::fs::remove_file(format!("{other}/a.txt")).unwrap();
    mount(&[]);
    let (code, words) = backup().await;
    assert_eq!(code, "part_unmounted", "{words}");
    assert!(
        words.starts_with(&format!("{other} is empty")) && !words.contains(&one),
        "{words}"
    );
    // With nothing else, there is no backup; and a save after that forgets nothing.
    std::fs::remove_file(format!("{one}/a.txt")).unwrap();
    mount(&[&one]);
    std::fs::write(format!("{one}/b.txt"), "x").unwrap();
    assert_eq!(backup().await.0, "part_unmounted");
    std::fs::remove_file(format!("{one}/b.txt")).unwrap();
    mount(&[]);
    for _ in 0..2 {
        assert_eq!(backup().await.0, "part_unmounted", "the first one was emptied by somebody");
        engine.accept_stands(&plan).await;
    }
    // One folder alone: told as another disk, then empty, and the backup is not made. To save the plan
    // after that accepts nothing, not what was told the night before.
    document["paths"] = json!([other]);
    engine.store.save_plan(Some(&plan), &document).await.unwrap();
    mount(&[&other]);
    std::fs::write(format!("{other}/a.txt"), "x").unwrap();
    assert_eq!(backup().await.0, "");
    mount(&[]);
    assert_eq!(backup().await.0, "other_disk");
    std::fs::remove_file(format!("{other}/a.txt")).unwrap();
    for _ in 0..2 {
        assert_eq!(backup().await.0, "paths_unmounted");
        engine.accept_stands(&plan).await;
        assert!(engine.retention_waits(&plan).await, "nothing is as it was yet");
    }
}

/// A hook that stops containers takes away the volumes that are mounted only while they run: the
/// folder is there, and empty. It is not backed up so; what the hook mounts, and memory, are no matter.
#[tokio::test]
async fn what_a_hook_unmounts_is_told() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, repo, plan) = setup(dir.path()).await;
    let paths = crate::disks::tests::paths_in(dir.path());
    let mountinfo = paths.mountinfo.clone();
    engine.set_disks(Arc::new(crate::disks::Watch::new(paths)));
    let docs = std::fs::canonicalize(dir.path().join("data/docs")).unwrap();
    let at = |name: &str| docs.join(name).to_string_lossy().into_owned();
    for name in ["films", "music", "shm", "stays", "more"] {
        std::fs::create_dir_all(at(name)).unwrap();
        std::fs::write(at(&format!("{name}/a.txt")), "x").unwrap();
    }
    let (films, music, shm, stays, more) = (at("films"), at("music"), at("shm"), at("stays"), at("more"));
    let after = dir.path().join("after");
    let hooks = dir.path().join("hooks");
    std::fs::set_permissions(&hooks, std::fs::Permissions::from_mode(0o755)).unwrap();
    let text = format!(
        "#!/bin/sh\nrm -f {films}/* {music}/* {shm}/*\ncp {} {}\n",
        after.display(),
        mountinfo.display()
    );
    program(&hooks.join("down.sh"), &text);
    let mut document = serde_json::to_value(engine.store.config().plan(&plan).unwrap()).unwrap();
    document["hooks"] = json!({"before": "down.sh"});
    engine.store.save_plan(Some(&plan), &document).await.unwrap();
    let kept = ("/dev/sdd1", stays.as_str());
    let before = [
        (films.as_str(), "ext4", "/dev/sdz1"),
        (music.as_str(), "nfs4", "nas.lan:/music"),
        (shm.as_str(), "tmpfs", "tmpfs"),
        (kept.1, "ext4", kept.0),
    ];
    std::fs::write(&mountinfo, mounted_now(&before)).unwrap();
    std::fs::write(&after, mounted_now(&[(kept.1, "ext4", kept.0), (&more, "ext4", "/dev/sde1")])).unwrap();
    let told = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await.with_log();
    assert_eq!(
        (&told["status"], &told["error_code"]),
        (&json!(WARNING), &json!("part_unmounted")),
        "{told}"
    );
    let gone =
        |folder: &str, what: &str| format!("{folder} is empty, and {what} is not mounted there, as it was before the command");
    assert_eq!(
        told["error"],
        [gone(&films, "/dev/sdz1"), gone(&music, "nas.lan:/music")].join("; ")
    );
    std::fs::write(&mountinfo, mounted_now(&[(kept.1, "ext4", kept.0)])).unwrap();
    let op = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await;
    assert_eq!(op.status(), SUCCESS, "{:?}", op.with_log());
}

/// The dump of a database asked of the daemon of its container, where there is no program for it.
#[tokio::test]
async fn backs_up_a_dump_asked_of_a_container() {
    use crate::containers::Sockets;
    use crate::containers::daemon::tests::Fake;
    let dir = tempfile::tempdir().unwrap();
    let (engine, _, _) = setup(dir.path()).await;
    let fake = Fake::start(dir.path(), "podman.sock", json!([]));
    fake.set(|answers| answers.output = vec![(1, b"CREATE ROLE wiki;\n".to_vec())]);
    engine.store.set_dump_programs(crate::dbdump::Programs::default());
    engine.store.set_sockets(Sockets::of(&[("podman", &fake.socket)]));
    let disk = engine.store.config().storages[0].id.clone();
    let database = json!({"database": {"kind": "postgresql", "runtime": "podman", "container": "wiki-db", "user": "wiki"}, "db_password": "db-pw-123", "retries": 0});
    let plan = crate::store::tests::plan_on(&engine.store, dir.path(), &disk, "db", database).await;
    let target = engine
        .store
        .target(engine.store.config().repo(&plan.id).unwrap(), None)
        .unwrap();
    let init = ["init".to_string()];
    let made = engine
        .restic
        .run(&target, &init, None, None, None, false, &CancellationToken::new())
        .await;
    assert_eq!(made.unwrap().exit_code, 0);
    let op = run(&engine, BACKUP, &plan.id, Some(&plan.id), Value::Null).await;
    assert_eq!(op.status(), SUCCESS, "{:?}", op.with_log());
    let stored = || {
        let snapshots = std::fs::read_dir(dir.path().join("repos/disk/db/data")).unwrap();
        snapshots
            .filter_map(|entry| std::fs::read(entry.unwrap().path().join("postgresql-wiki-db-all-databases.sql")).ok())
            .collect::<Vec<_>>()
    };
    assert_eq!(stored(), [b"CREATE ROLE wiki;\n"]);
    // One that fails half-way, once restic reads it: nothing saved, and no password in its error.
    fake.set(|answers| {
        answers.output = vec![
            (1, vec![b'x'; 300_000]),
            (2, b"FATAL: no pg_hba.conf entry (db-pw-123)\n".to_vec()),
        ];
        answers.code = 1;
    });
    let op = run(&engine, BACKUP, &plan.id, Some(&plan.id), Value::Null).await;
    let told = op.with_log();
    assert_eq!(
        (&told["status"], &told["error_code"]),
        (&json!(FAILED), &json!("dump_failed"))
    );
    assert!(
        told["error"].as_str().unwrap().starts_with("FATAL: no pg_hba.conf entry"),
        "{told}"
    );
    assert!(!told.to_string().contains("db-pw-123"), "{told}");
    assert_eq!(stored().len(), 1);
}

/// A plan of a database streams its dump into the repository as one file, with the
/// password in the dump's environment only; a dump that fails saves nothing.
#[tokio::test]
async fn backs_up_database_dumps() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, _, _) = setup(dir.path()).await;
    let bin = dir.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let fakes = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fakes");
    for (name, from) in [
        ("pg_dump", "pg_dump"),
        ("pg_dumpall", "pg_dump"),
        ("mysqldump", "pg_dump"),
        ("runuser", "runuser"),
        ("docker", "docker"),
    ] {
        program(&bin.join(name), &std::fs::read_to_string(fakes.join(from)).unwrap());
    }
    let at = |name: &str| bin.join(name).to_string_lossy().into_owned();
    engine.store.set_dump_programs(crate::dbdump::Programs {
        pg_dump: at("pg_dump"),
        pg_dumpall: at("pg_dumpall"),
        mysqldump: at("mysqldump"),
        docker: at("docker"),
        runuser: at("runuser"),
        ..crate::dbdump::Programs::default()
    });
    let disk = engine.store.config().storages[0].id.clone();
    let plan = crate::store::tests::plan_on(
        &engine.store,
        dir.path(),
        &disk,
        "db",
        json!({"database": {"kind": "postgresql", "name": "nextcloud", "os_user": "postgres"}, "db_password": "db-pw-123"}),
    )
    .await;
    assert!(plan.paths.is_empty());
    assert_eq!(engine.store.vault().db_password(&plan.id), "db-pw-123");
    let repo = plan.id.clone();
    let target = engine.store.target(engine.store.config().repo(&repo).unwrap(), None).unwrap();
    let init = engine
        .restic
        .run(&target, &["init".into()], None, None, None, false, &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(init.exit_code, 0);
    let op = run(&engine, BACKUP, &repo, Some(&plan.id), Value::Null).await;
    assert_eq!(op.status(), SUCCESS, "{:?}", op.with_log());
    let log = op.with_log()["log"].to_string();
    assert!(
        log.contains("Dumping nextcloud (postgresql) into postgresql-nextcloud.sql"),
        "{log}"
    );
    assert!(!log.contains("db-pw-123"), "{log}");
    // The extended log has its program, how long it took and, where it fails, all that it said; never the password.
    let of_dump = |op: &Operation| {
        let told = steps::tests::told(&engine.steps, op.id);
        assert!(!told.iter().any(|(.., text)| text.contains("db-pw-123")), "{told:?}");
        let of_it = told
            .into_iter()
            .filter(|(source, _, text)| source == SOURCE_QUICKREST && text.contains("dump"));
        of_it.map(|(_, level, text)| (level, text)).collect::<Vec<_>>()
    };
    let told = of_dump(&op);
    let start = format!(
        "Start: {} -u postgres -- {} --no-password --dbname=nextcloud",
        at("runuser"),
        at("pg_dump")
    );
    assert!(told.contains(&("step", start)), "{told:?}");
    assert!(
        told.iter()
            .any(|(level, text)| *level == "step" && text.starts_with("End: pg_dump ended well, after ")),
        "{told:?}"
    );
    let stored = |name: &str| {
        std::fs::read_dir(dir.path().join("repos/disk/db/data"))
            .unwrap()
            .map(|e| e.unwrap().path().join(name))
            .filter(|p| p.exists())
            .map(|p| std::fs::read_to_string(p).unwrap())
            .collect::<Vec<_>>()
    };
    let dumps = stored("postgresql-nextcloud.sql");
    assert_eq!(dumps.len(), 1);
    // As postgres, the password in its environment only, never restic's.
    assert!(
        dumps[0]
            .starts_with("-- as postgres\n-- pg_dump --no-password --dbname=nextcloud\n-- environment: PGPASSWORD db-pw-123"),
        "{}",
        dumps[0]
    );
    assert!(dumps[0].contains("INSERT INTO t VALUES (99);"));
    // What rclone says that it carries is told of a dump too.
    let carries = dir.path().join("carries");
    std::fs::write(&carries, "2.500 MiB/s").unwrap();
    let op = engine
        .submit(BACKUP, &repo, Some(&plan.id), "manual", Value::Null)
        .await
        .unwrap();
    until(|| op.public()["progress"]["bytes_per_second"] == 2_621_440).await;
    assert!(lock(&op.state).pace.is_like(&Pace::sending(32 << 20)));
    std::fs::remove_file(&carries).unwrap();
    assert_eq!(soon(&op).await.0, SUCCESS);
    // The restore test reads the dump back (there is no file here to compare it with).
    let op = run(&engine, VERIFY, &repo, None, Value::Null).await;
    assert_eq!(op.status(), SUCCESS, "{:?}", op.with_log());

    // A dump that fails half-way: nothing saved, the server's words in the error.
    let mut document = serde_json::to_value(engine.store.config().plan(&plan.id).unwrap()).unwrap();
    document["database"]["name"] = json!("broken");
    document["retries"] = json!(0);
    engine.store.save_plan(Some(&plan.id), &document).await.unwrap();
    let op = run(&engine, BACKUP, &repo, Some(&plan.id), Value::Null).await;
    assert_eq!(op.error_code().as_deref(), Some("dump_failed"), "{:?}", op.with_log());
    assert!(
        op.with_log()["error"]
            .as_str()
            .unwrap()
            .contains("database \"broken\" does not exist")
    );
    assert!(stored("postgresql-broken.sql").is_empty());
    let told = of_dump(&op);
    let has = |level: &str, begins: &str| told.iter().any(|one| one.0 == level && one.1.starts_with(begins));
    assert!(
        has("error", "[pg_dump] ") && has("warning", "End: pg_dump failed, after "),
        "{told:?}"
    );

    // MySQL in a Docker container: every database, the password passed by name.
    document["database"] = json!({"kind": "mysql", "runtime": "docker", "container": "db-1", "user": "root"});
    document["db_password"] = json!("my-pw");
    engine.store.save_plan(Some(&plan.id), &document).await.unwrap();
    let op = run(&engine, BACKUP, &repo, Some(&plan.id), Value::Null).await;
    assert_eq!(op.status(), SUCCESS, "{:?}", op.with_log());
    let dumps = stored("mysql-db-1-all-databases.sql");
    assert!(
        dumps[0].starts_with(
            "-- container db-1 \n-- mysqldump --default-character-set=utf8mb4 --max-allowed-packet=1G --single-transaction"
        ),
        "{}",
        dumps[0]
    );
    assert!(
        dumps[0].contains("--all-databases\n-- environment: MYSQL_PWD my-pw"),
        "{}",
        dumps[0]
    );
    // A user who sees one of them alone has that one in the dump, whose program says nothing: a warning, with who it is.
    for (user, name, status, code) in [
        ("few", "", WARNING, Some("dump_not_all")),
        ("few", "shop", SUCCESS, None),
        ("root", "", SUCCESS, None),
    ] {
        (document["database"]["user"], document["database"]["name"]) = (json!(user), json!(name));
        engine.store.save_plan(Some(&plan.id), &document).await.unwrap();
        let told = run(&engine, BACKUP, &repo, Some(&plan.id), Value::Null).await.with_log();
        assert_eq!(
            (told["status"].as_str(), told["error_code"].as_str()),
            (Some(status), code),
            "{user} {name}: {told}"
        );
        assert!(
            code.is_none() || told["error"].as_str().unwrap().contains("that few may see"),
            "{told}"
        );
    }
    // A container that is not running.
    document["database"]["container"] = json!("stopped");
    engine.store.save_plan(Some(&plan.id), &document).await.unwrap();
    let op = run(&engine, BACKUP, &repo, Some(&plan.id), Value::Null).await;
    assert!(op.with_log()["error"].as_str().unwrap().contains("is not running"));
    // No program to dump with.
    document["database"] = json!({"kind": "mariadb"});
    engine.store.save_plan(Some(&plan.id), &document).await.unwrap();
    let op = run(&engine, BACKUP, &repo, Some(&plan.id), Value::Null).await;
    assert_eq!(
        op.status(),
        SUCCESS,
        "mysqldump stands in for mariadb-dump: {:?}",
        op.with_log()
    );
    // On a storage that is read-only by now the dump is given up at once, and the reason is not that of the dump.
    let refused = dir.path().join("repos/disk/db/nothing-written");
    std::fs::write(&refused, "read-only").unwrap();
    let op = engine
        .submit(BACKUP, &repo, Some(&plan.id), "manual", Value::Null)
        .await
        .unwrap();
    let (status, told) = soon(&op).await;
    assert_eq!(
        (status.as_str(), told["error_code"].as_str()),
        (FAILED, Some("storage_read_only")),
        "{told}"
    );
    std::fs::remove_file(&refused).unwrap();
    // Back to folders: the password is dropped.
    document["database"] = Value::Null;
    document["paths"] = json!([dir.path().join("data").to_string_lossy()]);
    engine.store.save_plan(Some(&plan.id), &document).await.unwrap();
    assert_eq!(engine.store.vault().db_password(&plan.id), "");
}

/// Whether this machine lets a user make a mount namespace in a user namespace of its own
/// (some systems forbid it): the backups from snapshots run in one in the tests.
async fn user_namespaces() -> bool {
    let mut command = tokio::process::Command::new("/bin/true");
    crate::fssnap::tests::user_binds().apply(command.as_std_mut());
    command.status().await.is_ok_and(|s| s.success())
}

/// A backup reads its folders from snapshots of their filesystems, bound over them in
/// restic's namespace: the paths in the repository are the folders', the leftovers of an
/// interrupted run are removed first, and the snapshots after.
#[tokio::test]
async fn backs_up_from_snapshots() {
    if !user_namespaces().await {
        eprintln!("no user namespaces here: the backup from snapshots is not tried");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (engine, repo, plan) = setup(dir.path()).await;
    let data = dir.path().join("data");
    let pool = data.join("pool");
    std::fs::create_dir_all(&pool).unwrap();
    std::fs::write(pool.join("db.bin"), "live").unwrap();
    let bin = dir.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let fakes = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fakes");
    for name in ["zfs", "btrfs"] {
        program(&bin.join(name), &std::fs::read_to_string(fakes.join(name)).unwrap());
    }
    std::fs::write(bin.join("zfs.json"), json!({"tank/pool": pool}).to_string()).unwrap();
    // The folder is a subvolume of its own ("data", mounted as distributions mount "@home"),
    // with three inside it, one read-only and one inside another: a snapshot of a subvolume
    // leaves those inside it empty, so each is read from its own (or, read-only, as it is).
    // btrfs lists those inside the folder's subvolume from there ("nested"), so only their IDs
    // say where they are.
    for (name, file) in [
        ("nested", "file.txt"),
        ("nested/deep", "deep.txt"),
        ("frozen", "old.txt"),
        ("frozen", ".readonly"),
    ] {
        std::fs::create_dir_all(data.join(name)).unwrap();
        std::fs::write(data.join(name).join(file), "inside").unwrap();
    }
    std::fs::write(
        bin.join("subvolumes.txt"),
        format!(
            "ID 256 gen 9 top level 5 path data\nID 257 gen 9 top level 256 path data/nested\n\
             ID 258 gen 9 top level 256 path data/frozen\nID 260 gen 9 top level 257 path data/nested/deep\n\
             ID 259 gen 9 top level 256 path data/{}/quickrest-{plan}-7\n",
            crate::fssnap::SNAPSHOT_DIR
        ),
    )
    .unwrap();
    let mountinfo = dir.path().join("mountinfo");
    std::fs::write(
        &mountinfo,
        format!(
            "1 0 0:1 / / rw - ext4 /dev/sda1 rw\n2 1 0:2 /data {} rw - btrfs /dev/sdb rw\n3 2 0:3 / {} rw - zfs tank/pool rw\n",
            data.display(),
            pool.display()
        ),
    )
    .unwrap();
    engine.store.set_snapshot_tools(crate::fssnap::Tools {
        zfs: bin.join("zfs").to_string_lossy().into_owned(),
        btrfs: bin.join("btrfs").to_string_lossy().into_owned(),
        mountinfo,
        namespace: true,
        zfs_device: bin.clone(),
        user_ns: true,
        plain_subvolumes: true,
    });
    let mut document = serde_json::to_value(engine.store.config().plan(&plan).unwrap()).unwrap();
    document["fs_snapshot"] = json!(true);
    engine.store.save_plan(Some(&plan), &document).await.unwrap();
    // Left by a backup cut by a crash, in the folder the service made (its own, closed).
    let left = data.join(crate::fssnap::SNAPSHOT_DIR).join(format!("quickrest-{plan}-7"));
    std::fs::create_dir_all(&left).unwrap();
    std::fs::set_permissions(left.parent().unwrap(), std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::create_dir_all(pool.join(format!(".zfs/snapshot/quickrest-{plan}-6"))).unwrap();

    let op = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await;
    assert_eq!(op.status(), SUCCESS, "{:?}", op.with_log());
    let log = op.with_log()["log"].to_string();
    assert!(log.contains("Removed 2 snapshots left by an interrupted backup"), "{log}");
    assert!(
        log.contains("from the btrfs snapshot") && log.contains("from the ZFS snapshot tank/pool@"),
        "{log}"
    );
    assert!(log.contains("Snapshots removed"), "{log}");
    // Read from the snapshots, at the folders' own paths.
    let snapshot = std::fs::read_dir(dir.path().join("repos/disk/main/data"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| p.join(data.strip_prefix("/").unwrap()).exists())
        .unwrap();
    let stored = |path: &std::path::Path| snapshot.join(path.strip_prefix("/").unwrap());
    assert_eq!(
        std::fs::read_to_string(stored(&data.join("BTRFS.txt"))).unwrap(),
        "from the btrfs snapshot"
    );
    assert_eq!(
        std::fs::read_to_string(stored(&pool.join("ZFS.txt"))).unwrap(),
        "from the zfs snapshot"
    );
    assert_eq!(std::fs::read_to_string(stored(&pool.join("db.bin"))).unwrap(), "live");
    // The subvolumes inside are in the backup: one from its own snapshot, the
    // read-only one as it is.
    assert_eq!(
        std::fs::read_to_string(stored(&data.join("nested/file.txt"))).unwrap(),
        "inside"
    );
    assert!(stored(&data.join("nested/BTRFS.txt")).exists());
    assert_eq!(
        std::fs::read_to_string(stored(&data.join("nested/deep/deep.txt"))).unwrap(),
        "inside"
    );
    assert!(stored(&data.join("nested/deep/BTRFS.txt")).exists());
    assert_eq!(
        std::fs::read_to_string(stored(&data.join("frozen/old.txt"))).unwrap(),
        "inside"
    );
    assert!(!stored(&data.join("frozen/BTRFS.txt")).exists());
    assert!(log.contains("a read-only subvolume does not change"), "{log}");
    assert_eq!(
        std::fs::read_dir(data.join("nested").join(crate::fssnap::SNAPSHOT_DIR))
            .unwrap()
            .count(),
        0
    );
    // Nothing left, nothing changed outside restic's namespace.
    assert_eq!(std::fs::read_dir(data.join(crate::fssnap::SNAPSHOT_DIR)).unwrap().count(), 0);
    assert_eq!(std::fs::read_dir(pool.join(".zfs/snapshot")).unwrap().count(), 0);
    assert!(!data.join("BTRFS.txt").exists());
    let calls = std::fs::read_to_string(bin.join("tools.log")).unwrap();
    assert!(
        calls.contains(&format!("zfs snapshot tank/pool@quickrest-{plan}-{}", op.id)),
        "{calls}"
    );
    assert!(calls.contains("btrfs subvolume snapshot -r"), "{calls}");

    // Staying on one filesystem: the ZFS dataset inside is not snapshotted.
    document["one_file_system"] = json!(true);
    engine.store.save_plan(Some(&plan), &document).await.unwrap();

    // The owner of the folder puts a link, or a folder open to others, where the snapshots
    // go: nothing is made through it, nothing in it is removed, and the backup says why.
    let snapshots = data.join(crate::fssnap::SNAPSHOT_DIR);
    let elsewhere = dir.path().join("elsewhere");
    std::fs::create_dir_all(elsewhere.join(format!("quickrest-{plan}-3"))).unwrap();
    std::fs::set_permissions(&elsewhere, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::remove_dir(&snapshots).unwrap();
    std::os::unix::fs::symlink(&elsewhere, &snapshots).unwrap();
    let before = std::fs::read_to_string(bin.join("tools.log")).unwrap();
    let op = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await;
    assert_eq!(op.error_code().as_deref(), Some("snapshot_failed"), "{:?}", op.with_log());
    assert!(
        op.row().error.unwrap().contains("is not a folder QuickRest made"),
        "{:?}",
        op.row()
    );
    assert!(elsewhere.join(format!("quickrest-{plan}-3")).is_dir());
    assert_eq!(std::fs::read_dir(&elsewhere).unwrap().count(), 1);
    assert_eq!(
        std::fs::read_to_string(bin.join("tools.log")).unwrap(),
        before,
        "no program was run"
    );
    std::fs::remove_file(&snapshots).unwrap();
    std::fs::create_dir(&snapshots).unwrap();
    std::fs::set_permissions(&snapshots, std::fs::Permissions::from_mode(0o755)).unwrap();
    let op = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await;
    assert_eq!(op.error_code().as_deref(), Some("snapshot_failed"), "{:?}", op.with_log());
    std::fs::remove_dir(&snapshots).unwrap();
    std::fs::remove_file(bin.join("tools.log")).unwrap();
    let op = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await;
    assert_eq!(op.status(), SUCCESS, "{:?}", op.with_log());
    assert!(
        !std::fs::read_to_string(bin.join("tools.log"))
            .unwrap()
            .contains("zfs snapshot")
    );

    // A snapshot that cannot be taken fails the backup, and what was taken is removed.
    std::fs::write(bin.join("zfs.json"), json!({"fail": pool}).to_string()).unwrap();
    let info = dir.path().join("mountinfo");
    let text = std::fs::read_to_string(&info).unwrap().replace("tank/pool", "fail");
    std::fs::write(&info, &text).unwrap();
    document["one_file_system"] = json!(false);
    engine.store.save_plan(Some(&plan), &document).await.unwrap();
    let op = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await;
    assert_eq!(op.error_code().as_deref(), Some("snapshot_failed"));
    assert!(op.with_log()["log"].to_string().contains("dataset is busy"));

    // A folder on a filesystem without snapshots: refused when saved.
    std::fs::write(&info, "1 0 0:1 / / rw - ext4 /dev/sda1 rw\n").unwrap();
    let err = engine.store.save_plan(Some(&plan), &document).await.unwrap_err();
    assert!(format!("{err:?}").contains("snapshot_unsupported"), "{err:?}");

    // A share mounted inside, whose server is off, is left out before anybody looks into it to have it there as it is.
    std::fs::write(bin.join("zfs.json"), json!({"tank/pool": pool}).to_string()).unwrap();
    let nas = data.join("nas");
    std::fs::create_dir(&nas).unwrap();
    let table = text.replace(" fail ", " tank/pool ");
    let table = format!("{table}4 2 0:4 / {} rw - nfs4 nas.lan:/films rw\n", nas.display());
    let paths = crate::disks::tests::paths_in(dir.path());
    std::fs::write(&info, &table).unwrap();
    std::fs::write(&paths.mountinfo, &table).unwrap();
    engine.set_disks(Arc::new(crate::disks::Watch::new(paths)));
    let silence = crate::alive::tests::Silence::of(&nas);
    let op = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await;
    drop(silence);
    let ended = (op.status(), op.error_code());
    assert_eq!(ended, (WARNING.into(), Some("part_silent".into())), "{:?}", op.with_log());
    assert!(op.with_log()["log"].to_string().contains("from the ZFS snapshot tank/pool@"));
}

/// A plan that backs up from snapshots is refused when saved where the service may not
/// make a mount namespace (the packaged sandbox): said then, not at the first backup.
#[tokio::test]
async fn snapshots_need_what_the_install_allows() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, _, plan) = setup(dir.path()).await;
    let data = dir.path().join("data");
    let mountinfo = dir.path().join("mountinfo");
    std::fs::write(
        &mountinfo,
        format!(
            "1 0 0:1 / / rw - ext4 /dev/sda1 rw\n2 1 0:2 / {} rw - btrfs /dev/sdb rw\n",
            data.display()
        ),
    )
    .unwrap();
    engine.store.set_snapshot_tools(crate::fssnap::Tools {
        btrfs: "/bin/btrfs".into(),
        mountinfo,
        ..Default::default()
    });
    let mut document = serde_json::to_value(engine.store.config().plan(&plan).unwrap()).unwrap();
    document["fs_snapshot"] = json!(true);
    let err = engine.store.save_plan(Some(&plan), &document).await.unwrap_err();
    assert!(format!("{err:?}").contains("snapshot_no_namespace"), "{err:?}");
}

#[test]
fn prune_budget() {
    assert_eq!(prune_args(0), vec!["prune"]);
    assert_eq!(prune_args(50), vec!["prune", "--max-repack-size=50G"]);
}

/// A repository's snapshot list is kept until an operation that may change it ends;
/// one read before such an end is never kept after it.
#[tokio::test]
async fn snapshot_lists_kept_and_dropped() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, repo, plan) = setup(dir.path()).await;
    let list = json!({"snapshots": [], "at": 1.0});
    engine
        .keep_snapshot_list(&repo, engine.snapshot_list_generation(), list.clone())
        .await;
    assert_eq!(engine.cached_snapshot_list(&repo).await, Some(list.clone()));
    // Commands that only read leave it; one that writes drops it.
    run(&engine, COMMAND, &repo, Some(&plan), json!({"args": ["snapshots"]})).await;
    assert!(engine.cached_snapshot_list(&repo).await.is_some());
    run(&engine, STATS, &repo, None, Value::Null).await;
    assert!(engine.cached_snapshot_list(&repo).await.is_some());
    run(
        &engine,
        COMMAND,
        &repo,
        Some(&plan),
        json!({"args": ["tag", "--add", "x", "latest"]}),
    )
    .await;
    assert_eq!(engine.cached_snapshot_list(&repo).await, None);
    // Read before a drop, kept after it: never.
    let before = engine.snapshot_list_generation();
    engine.drop_snapshot_lists(vec![repo.clone()]).await;
    engine.keep_snapshot_list(&repo, before, list.clone()).await;
    assert_eq!(engine.cached_snapshot_list(&repo).await, None);
    // A backup drops it too.
    engine
        .keep_snapshot_list(&repo, engine.snapshot_list_generation(), list)
        .await;
    run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await;
    assert_eq!(engine.cached_snapshot_list(&repo).await, None);
    // Something else in meta is no list.
    engine.history.set_meta(&snapshot_list_key(&repo), "{\"at\": 1}").unwrap();
    assert_eq!(engine.cached_snapshot_list(&repo).await, None);
    // After the state is replaced, every list goes, and nothing else of meta.
    let list = json!({"snapshots": [], "at": 1.0});
    for id in [repo.as_str(), "other000"] {
        engine
            .keep_snapshot_list(id, engine.snapshot_list_generation(), list.clone())
            .await;
    }
    engine.history.set_meta("stats:x", "{}").unwrap();
    // Nor is a last snapshot waited for in a repository that may be another one.
    for key in ["put:x", "put_config:x"] {
        engine.history.set_meta(key, "1").unwrap();
    }
    let before = engine.snapshot_list_generation();
    engine.drop_all_snapshot_lists().await;
    assert!(engine.snapshot_list_generation() > before);
    assert_eq!(engine.cached_snapshot_list(&repo).await, None);
    assert_eq!(engine.cached_snapshot_list("other000").await, None);
    assert_eq!(engine.history.get_meta("stats:x").unwrap().as_deref(), Some("{}"));
    assert!(
        ["put:x", "put_config:x"]
            .iter()
            .all(|key| engine.history.get_meta(key).unwrap().is_none())
    );
}

#[tokio::test]
async fn backups_with_retention() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, repo, plan) = setup(dir.path()).await;
    let done = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&done);
    engine.set_on_done(Box::new(move |op| seen.lock().unwrap().push(op.status())));
    for _ in 0..3 {
        let op = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await;
        assert_eq!(op.status(), SUCCESS, "{:?}", op.with_log());
    }
    let op = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await;
    let summary = op.row().summary.unwrap();
    assert_eq!(summary["forgot"], 1);
    // Measured after each backup, for the use of the storage over time.
    assert_eq!(
        (summary["repo_size"].clone(), summary["repo_uncompressed"].clone()),
        (json!(1234), json!(2000))
    );
    assert_eq!(done.lock().unwrap().len(), 4);
    assert_eq!(engine.store.tested("repo", &repo)["state"], "ok");
    let record = engine.history.get(op.id).unwrap().unwrap();
    assert_eq!(record.row.status, SUCCESS);
    assert!(record.log.unwrap().iter().any(|l| l.contains("Retention")));
    let forget = run(&engine, FORGET, &repo, Some(&plan), Value::Null).await;
    assert_eq!(forget.status(), SUCCESS);
    let stats = run(&engine, STATS, &repo, None, Value::Null).await;
    // The plan's two, and the configuration's.
    assert_eq!(stats.row().summary.unwrap()["snapshots_count"], 3);
    assert!(engine.history.get_meta(&format!("stats:{repo}")).unwrap().is_some());
    for kind in [PRUNE, CHECK, UNLOCK] {
        assert_eq!(run(&engine, kind, &repo, None, Value::Null).await.status(), SUCCESS, "{kind}");
    }
    let snapshots = engine
        .restic
        .json(
            &engine.store.target(engine.store.config().repo(&repo).unwrap(), None).unwrap(),
            &["snapshots"],
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    let id = snapshots[0]["id"].as_str().unwrap().to_string();
    let chosen = run(&engine, FORGET, &repo, None, json!({"snapshots": [id]})).await;
    assert_eq!(chosen.row().summary.unwrap()["forgot"], 1);
}

/// A pinned snapshot outlives the retention in the plan's repository and in its replica,
/// where it is the same snapshot and not a second copy; it is not deleted by hand; once
/// unpinned the retention removes it. Nothing is pinned with PROTECT_SNAPSHOTS.
#[tokio::test]
async fn pinned_snapshots() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, repo, plan) = setup(dir.path()).await;
    let store = Arc::clone(&engine.store);
    let mut document = serde_json::to_value(store.config().plan(&plan).unwrap()).unwrap();
    document["replicas"] = json!([{"storage": store.config().repo(&plan).unwrap().storage, "path": "copy"}]);
    let saved = store.save_plan(Some(&plan), &document).await.unwrap();
    let replica = saved.replicas[0].id.clone();
    let target_of = |id: &str| store.target(store.config().repo(id).unwrap(), None).unwrap();
    let init = engine
        .restic
        .run(
            &target_of(&replica),
            &["init".into()],
            None,
            None,
            None,
            false,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(init.exit_code, 0);
    // The plan's snapshots of a repository: (ID, first ID, pinned), oldest first.
    let listed = async |id: &str| {
        let list = engine
            .restic
            .json(&target_of(id), &["snapshots"], &CancellationToken::new())
            .await
            .unwrap();
        list.as_array()
            .unwrap()
            .iter()
            .filter(|s| !has_tag(s, CONFIG_TAG))
            .map(|s| (s["id"].as_str().unwrap().to_string(), first_id(s).to_string(), is_pinned(s)))
            .collect::<Vec<_>>()
    };
    let backup = async || {
        let op = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await;
        assert_eq!(op.status(), SUCCESS, "{:?}", op.with_log());
    };
    backup().await;
    let first = listed(&repo).await[0].0.clone();
    // Pinned in both repositories; a second time changes nothing.
    let op = run(&engine, PIN, &repo, None, json!({"snapshot": &first[..8], "pinned": true})).await;
    assert_eq!(op.status(), SUCCESS, "{:?}", op.with_log());
    assert_eq!(op.row().summary.unwrap(), json!({"pinned": true, "snapshots": 2}));
    let pinned = listed(&repo).await[0].clone();
    assert_eq!((pinned.1.as_str(), pinned.2), (first.as_str(), true));
    assert_ne!(pinned.0, first);
    let again = run(&engine, PIN, &repo, None, json!({"snapshot": pinned.0, "pinned": true})).await;
    assert_eq!(again.status(), SUCCESS);
    assert_eq!(listed(&repo).await[0].0, pinned.0);
    // The retention keeps two, and the pinned one besides, here and in the replica.
    for _ in 0..3 {
        backup().await;
    }
    for id in [&repo, &replica] {
        let now = listed(id).await;
        assert_eq!(now.len(), 3, "{id}: {now:?}");
        assert_eq!(now.iter().filter(|s| s.2).count(), 1, "{id}: {now:?}");
        assert!(now[0].2 && now[0].1 == first, "{id}: {now:?}");
    }
    // Not deleted by hand, alone or among others.
    let other = listed(&repo).await[1].0.clone();
    let forget = run(&engine, FORGET, &repo, None, json!({"snapshots": [other, pinned.0]})).await;
    assert_eq!(forget.error_code().as_deref(), Some("snapshot_pinned"));
    assert!(listed(&repo).await.iter().any(|s| s.0 == pinned.0));
    // A snapshot that is not there, and the configuration's own.
    let unknown = run(
        &engine,
        PIN,
        &repo,
        None,
        json!({"snapshot": "0123456789abcdef", "pinned": true}),
    )
    .await;
    assert_eq!(unknown.error_code().as_deref(), Some("snapshot_unknown"));
    let list = engine
        .restic
        .json(&target_of(&repo), &["snapshots"], &CancellationToken::new())
        .await
        .unwrap();
    let config = list.as_array().unwrap().iter().find(|s| has_tag(s, CONFIG_TAG)).unwrap();
    let own = run(&engine, PIN, &repo, None, json!({"snapshot": config["id"], "pinned": true})).await;
    assert_eq!(own.error_code().as_deref(), Some("snapshot_invalid"));
    // Unpinned (asked on the replica, with the ID it has there): the retention removes it.
    let there = listed(&replica).await[0].0.clone();
    let op = run(&engine, PIN, &replica, None, json!({"snapshot": there, "pinned": false})).await;
    assert_eq!(op.status(), SUCCESS, "{:?}", op.with_log());
    assert_eq!(op.row().summary.unwrap(), json!({"pinned": false, "snapshots": 2}));
    backup().await;
    for id in [&repo, &replica] {
        let now = listed(id).await;
        assert_eq!(now.len(), 2, "{id}: {now:?}");
        assert!(now.iter().all(|s| !s.2 && s.1 != first), "{id}: {now:?}");
    }
    // With deletions that wait, the retention never writes a pinned snapshot down.
    let oldest = listed(&repo).await[0].0.clone();
    let op = run(&engine, PIN, &repo, None, json!({"snapshot": oldest, "pinned": true})).await;
    assert_eq!(op.status(), SUCCESS, "{:?}", op.with_log());
    let oldest = listed(&repo).await[0].clone();
    assert!(oldest.2);
    store.save_settings(&json!({"delete_delay": 24})).await.unwrap();
    backup().await;
    backup().await;
    let waiting = engine.deletions.list();
    assert_eq!(waiting.iter().filter(|d| d.repo == repo).count(), 1, "{waiting:?}");
    assert!(waiting.iter().all(|d| d.snapshot != oldest.0), "{waiting:?}");
    assert!(listed(&repo).await.iter().any(|s| s.0 == oldest.0));
    // Where nothing may be removed, nothing is pinned: restic removes the old snapshot.
    let protected = Engine::new(
        Arc::clone(&store),
        Arc::clone(&engine.restic),
        LogBuffer::new(100, false),
        "testhost",
        dir.path().join("tmp2"),
        true,
    );
    let newest = listed(&repo).await[0].0.clone();
    let op = run(&protected, PIN, &repo, None, json!({"snapshot": newest, "pinned": true})).await;
    assert_eq!(op.error_code().as_deref(), Some("snapshots_protected"));
}

/// The snapshots a plan did not make (an imported repository's) are left alone by its
/// retention until they are adopted; then they count as its own.
#[tokio::test]
async fn adopts_imported_snapshots() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, repo, plan) = setup(dir.path()).await;
    let target = engine.store.target(engine.store.config().repo(&repo).unwrap(), None).unwrap();
    let data = dir.path().join("data").to_string_lossy().into_owned();
    // Made before the plan: by restic alone, and by a plan of an install that is no more.
    for tag in ["--tag=mine", "--tag=qr-plan-gone0000"] {
        let made = engine
            .restic
            .run(
                &target,
                &["backup".into(), tag.into(), "--".into(), data.clone()],
                None,
                None,
                None,
                false,
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(made.exit_code, 0);
    }
    let tags = async || {
        let list = engine
            .restic
            .json(&target, &["snapshots"], &CancellationToken::new())
            .await
            .unwrap();
        list.as_array()
            .unwrap()
            .iter()
            .filter(|s| !has_tag(s, CONFIG_TAG))
            .map(|s| {
                s["tags"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|t| t.as_str().unwrap().to_string())
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>()
    };
    // The plan keeps two of its own: the two that were there stay.
    for _ in 0..3 {
        let op = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await;
        assert_eq!(op.status(), SUCCESS, "{:?}", op.with_log());
    }
    let own = format!("qr-plan-{plan}");
    let before = tags().await;
    assert_eq!(before.len(), 4, "{before:?}");
    assert_eq!(before.iter().filter(|t| t.contains(&own)).count(), 2, "{before:?}");
    // Adopted: the plan's tag on each, the other plan's gone, the user's own kept.
    let op = run(&engine, ADOPT, &repo, None, Value::Null).await;
    assert_eq!(op.status(), SUCCESS, "{:?}", op.with_log());
    assert_eq!(op.row().summary.unwrap()["adopted"], 2);
    let after = tags().await;
    assert!(after.iter().all(|t| t.contains(&own)), "{after:?}");
    assert!(after.iter().all(|t| !t.iter().any(|x| x == "qr-plan-gone0000")), "{after:?}");
    assert!(after.iter().any(|t| t.iter().any(|x| x == "mine")), "{after:?}");
    // A second time finds none; the retention now counts them all.
    let again = run(&engine, ADOPT, &repo, None, Value::Null).await;
    assert_eq!(again.row().summary.unwrap()["adopted"], 0);
    let op = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await;
    assert_eq!(op.status(), SUCCESS, "{:?}", op.with_log());
    assert_eq!(tags().await.len(), 2);
}

/// After a lost machine a plan made again has the snapshots of the one before, in its repository and in the copy: they are
/// made its own in both, and the next backup copies none of them a second time. One that the copy alone has stays as it is.
#[tokio::test]
async fn what_is_made_the_plans_is_so_in_its_copy() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, [main, copy], _) = plan_with_a_copy(dir.path()).await;
    let never = CancellationToken::new();
    let target = |repo: &str| engine.store.target(engine.store.config().repo(repo).unwrap(), None).unwrap();
    let docs = dir.path().join("data/docs").to_string_lossy().into_owned();
    let alone = ["backup", "--tag=qr-plan-gone0000", "--", &docs].map(str::to_string);
    let made = engine
        .restic
        .run(&target(&copy), &alone, None, None, None, false, &never)
        .await;
    assert_eq!(made.unwrap().exit_code, 0);
    // The plan that each is of, by its time.
    let plans = async |repo: &str| {
        let list = engine.restic.json(&target(repo), &["snapshots"], &never).await.unwrap();
        let of = |s: &Value| {
            s["tags"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(" ")
        };
        let list = list.as_array().unwrap().iter().filter(|s| !has_tag(s, CONFIG_TAG));
        list.map(|s| (s["time"].as_str().unwrap().to_string(), of(s)))
            .collect::<Vec<_>>()
    };
    let (own, gone) = (format!("qr-plan-{main}"), "qr-plan-gone0000");
    for repo in [&main, &copy] {
        let ids = engine.restic.json(&target(repo), &["snapshots"], &never).await.unwrap();
        let ids = ids
            .as_array()
            .unwrap()
            .iter()
            .filter(|s| has_tag(s, &own))
            .map(|s| s["id"].as_str().unwrap().to_string());
        let args = [format!("--add={gone}"), format!("--remove={own}"), "--".into()]
            .into_iter()
            .chain(ids);
        let args: Vec<String> = ["tag".to_string()].into_iter().chain(args).collect();
        let done = engine.restic.run(&target(repo), &args, None, None, None, false, &never).await;
        assert_eq!(done.unwrap().exit_code, 0);
    }
    assert_eq!((plans(&main).await.len(), plans(&copy).await.len()), (1, 2));
    let op = run(&engine, ADOPT, &main, None, Value::Null).await;
    assert_eq!(
        (op.status(), &op.row().summary.unwrap()["adopted"]),
        (SUCCESS.to_string(), &json!(1)),
        "{}",
        op.with_log()
    );
    let of = |plans: &[(String, String)]| plans.iter().map(|(_, plan)| plan.clone()).collect::<Vec<_>>();
    assert_eq!(of(&plans(&main).await), std::slice::from_ref(&own));
    let (mut there, mut both) = (of(&plans(&copy).await), [gone.to_string(), own.clone()]);
    there.sort();
    both.sort();
    assert_eq!(there, both);
    let made = run(&engine, BACKUP, &main, Some(&main), Value::Null).await;
    assert_eq!(made.status(), SUCCESS, "{}", made.with_log());
    assert_eq!(
        (plans(&main).await.len(), plans(&copy).await.len()),
        (2, 3),
        "{}",
        made.with_log()
    );
}

/// A plan at low priority: restic runs at the lowest niceness for its backup, its
/// retention and the copy to its replica; a check of the same repository does not.
#[tokio::test]
async fn low_priority_plans() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, repo, plan) = setup(dir.path()).await;
    let store = Arc::clone(&engine.store);
    let own = rustix::process::getpriority_process(None).unwrap();
    let priorities = dir.path().join("priorities");
    let said = || {
        let text = std::fs::read_to_string(&priorities).unwrap();
        std::fs::write(&priorities, "").unwrap();
        text.lines()
            .map(|l| {
                l.split_once(' ')
                    .map(|(c, n)| (c.to_string(), n.parse::<i32>().unwrap()))
                    .unwrap()
            })
            .collect::<Vec<_>>()
    };
    let mut document = serde_json::to_value(store.config().plan(&plan).unwrap()).unwrap();
    document["replicas"] = json!([{"storage": store.config().repo(&plan).unwrap().storage, "path": "copy"}]);
    let saved = store.save_plan(Some(&plan), &document).await.unwrap();
    let replica = store.config().repo(&saved.replicas[0].id).unwrap().clone();
    let target = store.target(&replica, None).unwrap();
    let init = engine
        .restic
        .run(&target, &["init".into()], None, None, None, false, &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(init.exit_code, 0);
    has_recovery_key(&store, &replica.id).await;
    std::fs::write(&priorities, "").unwrap();
    // As saved: every restic at the niceness quickrest itself has.
    let op = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await;
    assert_eq!(op.status(), SUCCESS, "{:?}", op.with_log());
    let usual = said();
    assert!(
        usual.iter().any(|(c, _)| c == "backup") && usual.iter().any(|(c, _)| c == "copy"),
        "{usual:?}"
    );
    assert!(usual.iter().all(|(_, n)| *n == own), "{usual:?}");
    // At low priority: the backup, the retention, the copy.
    document["low_priority"] = json!(true);
    store.save_plan(Some(&plan), &document).await.unwrap();
    let op = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await;
    assert_eq!(op.status(), SUCCESS, "{:?}", op.with_log());
    let low = said();
    for command in ["backup", "forget", "copy"] {
        assert!(low.iter().any(|(c, _)| c == command), "{command}: {low:?}");
    }
    assert!(low.iter().all(|(_, n)| *n == crate::procs::LOW_NICE), "{low:?}");
    // A check is not the plan's backup.
    assert_eq!(run(&engine, CHECK, &repo, None, Value::Null).await.status(), SUCCESS);
    let check = said();
    assert!(!check.is_empty() && check.iter().all(|(_, n)| *n == own), "{check:?}");
}

/// With a delay, the retention writes down what it would remove and deletes it once due,
/// never what was kept; a deletion chosen in the page runs only once it waited, and the
/// console deletes nothing.
#[tokio::test]
async fn deletions_wait() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, repo, plan) = setup(dir.path()).await;
    let seen = Arc::new(Mutex::new(Vec::new()));
    let told = Arc::clone(&seen);
    engine.set_on_delayed(Box::new(move |repo, count, _, _| {
        told.lock().unwrap().push((repo.to_string(), count));
    }));
    assert_eq!((engine.delete_delay(), engine.delete_delay_forced()), (0, None));
    engine.force_delete_delay(2);
    assert_eq!((engine.delete_delay(), engine.delete_delay_forced()), (2, Some(2)));
    let mut last = None;
    for _ in 0..3 {
        let op = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await;
        assert_eq!(op.status(), SUCCESS, "{:?}", op.with_log());
        last = Some(op);
    }
    let summary = last.unwrap().row().summary.unwrap();
    assert_eq!((summary["forgot"].clone(), summary["delayed"].clone()), (json!(0), json!(1)));
    assert_eq!(seen.lock().unwrap().len(), 1);
    let target = engine.store.target(engine.store.config().repo(&repo).unwrap(), None).unwrap();
    let ids = |engine: Arc<Engine>, target: Target| async move {
        let listed = engine
            .restic
            .json(&target, &["snapshots"], &CancellationToken::new())
            .await
            .unwrap();
        listed
            .as_array()
            .unwrap()
            .iter()
            .filter(|s| !s["tags"].to_string().contains(CONFIG_TAG))
            .map(|s| s["id"].as_str().unwrap().to_string())
            .collect::<Vec<String>>()
    };
    let before = ids(Arc::clone(&engine), target.clone()).await;
    assert_eq!(before.len(), 3);
    // Kept: the retention never deletes it.
    let first = engine.deletions.list()[0].clone();
    assert_eq!(
        (first.snapshot.as_str(), first.by.as_str()),
        (before[0].as_str(), "retention")
    );
    engine.deletions.keep(&[first.id], "ann").await.unwrap();
    // A fourth: the second waits too; made due now, the retention deletes it.
    run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await;
    engine.deletions.done(&repo, &[before[1].clone()]).await.unwrap();
    engine
        .deletions
        .retention(&repo, &plan, &[0, 1].map(|n| (before[n].clone(), None)), 0, 0)
        .await
        .unwrap();
    let forget = run(&engine, FORGET, &repo, Some(&plan), Value::Null).await;
    assert_eq!(forget.row().summary.unwrap()["forgot"], 1, "{:?}", forget.with_log());
    let after = ids(Arc::clone(&engine), target.clone()).await;
    assert!(after.contains(&before[0]) && !after.contains(&before[1]));
    // Chosen in the page: refused unless it waited its time.
    let chosen = json!({"snapshots": [before[2]]});
    let op = run(&engine, FORGET, &repo, None, chosen).await;
    assert_eq!(op.error_code().as_deref(), Some("deletions_delayed"));
    let gone = "deadbeefdeadbeef".to_string();
    engine
        .deletions
        .ask(&repo, &[before[2].clone(), gone.clone()], "ann", 0, 0)
        .await
        .unwrap();
    let due = json!({"snapshots": [before[2], gone], "delayed": true});
    let op = run(&engine, FORGET, &repo, None, due).await;
    assert_eq!(op.row().summary.unwrap()["forgot"], 1, "{:?}", op.with_log());
    assert!(!ids(Arc::clone(&engine), target).await.contains(&before[2]));
    assert!(engine.deletions.list().iter().all(|d| d.plan.is_some()));
    // Nothing left to delete: nothing runs.
    let op = run(
        &engine,
        FORGET,
        &repo,
        None,
        json!({"snapshots": [before[2]], "delayed": true}),
    )
    .await;
    assert_eq!(op.row().summary.unwrap()["forgot"], 0);
    let console = json!({"args": ["forget", before[0]]});
    let op = run(&engine, COMMAND, &repo, Some(&plan), console).await;
    assert_eq!(op.error_code().as_deref(), Some("deletions_delayed"));
}

/// A retention at work removes no more than it keeps, in the repository and in its copies, a copy made after a while too.
/// One that was changed to keep less, by mistake or by somebody who should not, removes more: that is out of the ordinary.
#[tokio::test]
async fn a_retention_at_work_and_one_that_was_changed() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, repos, _) = plan_with_a_copy(dir.path()).await;
    let store = Arc::clone(&engine.store);
    let names = repos.each_ref().map(|id| store.config().repo(id).unwrap().name.clone());
    let told = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&told);
    engine.set_on_delayed(Box::new(move |repo, many, _, usual| {
        seen.lock().unwrap().push((repo.to_string(), many, usual));
    }));
    engine.force_delete_delay(1);
    let keep = async |last: i64| {
        let mut document = serde_json::to_value(store.config().plan(&repos[0]).unwrap()).unwrap();
        document["retention"] = json!({"keep_last": last, "keep_daily": 0, "keep_weekly": 0, "keep_monthly": 0});
        store.save_plan(Some(&repos[0]), &document).await.unwrap();
    };
    let backup = async || {
        let op = run(&engine, BACKUP, &repos[0], Some(&repos[0]), Value::Null).await;
        assert_eq!(op.status(), SUCCESS, "{:?}", op.with_log());
        let mut all = std::mem::take(&mut *told.lock().unwrap());
        all.sort();
        all
    };
    let each = |many: usize, usual: bool| {
        let mut all: Vec<_> = names.iter().map(|name| (name.clone(), many, usual)).collect();
        all.sort();
        all
    };
    // One of them is there already. At work: as many go as come, be it one place alone.
    keep(4).await;
    for _ in 0..3 {
        assert!(backup().await.is_empty());
    }
    assert_eq!(backup().await, each(1, true));
    // Changed: three more go and two stay. Then it is at work again, with fewer places.
    keep(2).await;
    assert_eq!(backup().await, each(3, false));
    assert_eq!(backup().await, each(1, true));
    // Changed again: two go and one stays. With one place as many go as stay.
    keep(1).await;
    assert_eq!(backup().await, each(2, false));
    assert_eq!(backup().await, each(1, true));
}

/// A deletion that waited its time waits a little more while a restore of the plan waits or runs, which may
/// be of that very snapshot.
#[tokio::test]
async fn a_deletion_that_is_due_waits_for_a_restore() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, repo, plan) = setup(dir.path()).await;
    let (docs, go) = (dir.path().join("data/docs"), dir.path().join("go"));
    let hooks = dir.path().join("hooks");
    std::fs::set_permissions(&hooks, std::fs::Permissions::from_mode(0o755)).unwrap();
    let script = format!("#!/bin/sh\nwhile [ ! -e {} ]; do sleep 0.05; done\n", go.display());
    program(&hooks.join("wait.sh"), &script);
    let mut document = serde_json::to_value(engine.store.config().plan(&plan).unwrap()).unwrap();
    document["hooks"] = json!({"restore_before": "wait.sh"});
    engine.store.save_plan(Some(&plan), &document).await.unwrap();
    engine.force_delete_delay(1);
    let made = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await;
    let snapshot = made.row().summary.unwrap()["snapshot_id"].as_str().unwrap().to_string();
    engine
        .deletions
        .ask(&repo, std::slice::from_ref(&snapshot), "ann", 0, 0)
        .await
        .unwrap();
    let back = json!({"snapshot": snapshot, "paths": [docs], "into": "in_place", "existing": "replace"});
    let restore = engine.submit(RESTORE, &repo, None, "manual", back).await.unwrap();
    let due = json!({"snapshots": [snapshot], "delayed": true});
    let early = run(&engine, FORGET, &repo, None, due.clone()).await;
    // Of this plan: the deletions of another one go on.
    let disk = engine.store.config().storages[0].id.clone();
    let other = plan_on(&engine.store, dir.path(), &disk, "other", json!({})).await.id;
    let target = engine
        .store
        .target(engine.store.config().repo(&other).unwrap(), None)
        .unwrap();
    let init = ["init".to_string()];
    let never = CancellationToken::new();
    let done = engine.restic.run(&target, &init, None, None, None, false, &never).await;
    assert_eq!(done.unwrap().exit_code, 0);
    let made = run(&engine, BACKUP, &other, Some(&other), Value::Null).await;
    let one = made.row().summary.unwrap()["snapshot_id"].as_str().unwrap().to_string();
    engine
        .deletions
        .ask(&other, std::slice::from_ref(&one), "ann", 0, 0)
        .await
        .unwrap();
    let gone = run(&engine, FORGET, &other, None, json!({"snapshots": [one], "delayed": true})).await;
    assert_eq!(gone.row().summary.unwrap()["forgot"], 1, "{:?}", gone.with_log());
    std::fs::write(&go, "").unwrap();
    restore.finished().await;
    assert_eq!((early.status(), restore.status()), (SUCCESS.to_string(), SUCCESS.to_string()));
    assert!(
        early.with_log()["log"]
            .to_string()
            .contains("Not deleted yet: a restore of this plan")
    );
    assert_eq!(engine.deletions.list().len(), 1);
    let after = run(&engine, FORGET, &repo, None, due).await;
    assert_eq!(after.row().summary.unwrap()["forgot"], 1, "{:?}", after.with_log());
    assert!(engine.deletions.list().is_empty());
}

/// A deletion that is due and the retention asked by hand do not wait for a restore of the plan that has its
/// turn already, for hours perhaps, with the backups of the plan behind them; and one that had begun to wait
/// before the restore was asked looks again when its turn comes. One that somebody chose, with no delay, is
/// not left: it is made when its turn comes.
#[tokio::test]
async fn what_removes_snapshots_does_not_wait_for_a_restore() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, repo, plan) = setup(dir.path()).await;
    let made = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await;
    let snapshot = made.row().summary.unwrap()["snapshot_id"].as_str().unwrap().to_string();
    let made = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await;
    let another = made.row().summary.unwrap()["snapshot_id"].clone();
    let asked = std::slice::from_ref(&snapshot);
    engine.deletions.ask(&repo, asked, "ann", 0, 0).await.unwrap();
    let due = json!({"snapshots": [snapshot], "delayed": true});
    let left = async |op: &Operation, words: &str| {
        let (status, told) = soon(op).await;
        assert_eq!(status, SUCCESS, "{told}");
        assert!(told["log"].to_string().contains(words), "{told}");
        assert_eq!(engine.deletions.list().len(), 1);
    };
    // The restore has its turn, and its command waits.
    let (docs, go) = (dir.path().join("data/docs"), dir.path().join("go"));
    let hooks = dir.path().join("hooks");
    std::fs::set_permissions(&hooks, std::fs::Permissions::from_mode(0o755)).unwrap();
    let script = format!("#!/bin/sh\nwhile [ ! -e {} ]; do sleep 0.05; done\n", go.display());
    program(&hooks.join("wait.sh"), &script);
    let mut document = serde_json::to_value(engine.store.config().plan(&plan).unwrap()).unwrap();
    document["hooks"] = json!({"restore_before": "wait.sh"});
    engine.store.save_plan(Some(&plan), &document).await.unwrap();
    let back = json!({"snapshot": snapshot, "paths": [docs], "into": "in_place", "existing": "replace"});
    let restore = engine.submit(RESTORE, &repo, None, "manual", back.clone()).await.unwrap();
    while lock(&restore.state).phase != "before_hook" {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let deletion = engine.submit(FORGET, &repo, None, "delayed", due.clone()).await.unwrap();
    left(&deletion, "Not deleted yet: a restore of this plan").await;
    let by_hand = engine
        .submit(FORGET, &repo, Some(&plan), "manual", Value::Null)
        .await
        .unwrap();
    left(&by_hand, "Retention left to the next backup").await;
    let chosen = json!({"snapshots": [another]});
    let chosen = engine.submit(FORGET, &repo, None, "manual", chosen).await.unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        (chosen.status().as_str(), lock(&restore.state).phase.as_str()),
        (QUEUED, "before_hook")
    );
    std::fs::write(&go, "").unwrap();
    assert_eq!(soon(&restore).await.0, SUCCESS);
    let (status, told) = soon(&chosen).await;
    assert_eq!((status.as_str(), &told["summary"]["forgot"]), (SUCCESS, &json!(1)), "{told}");
    // Nor for a download straight from the page, which lasts as long as whoever takes it does.
    let download = engine.turns(&repo).share_first().await.of_a_download();
    let by_hand = engine
        .submit(FORGET, &repo, Some(&plan), "manual", Value::Null)
        .await
        .unwrap();
    left(&by_hand, "Retention left to the next backup").await;
    let deletion = engine.submit(FORGET, &repo, None, "delayed", due.clone()).await.unwrap();
    left(&deletion, "Not deleted yet: a restore of this plan, or a download from it").await;
    drop(download);
    assert!(!engine.turns(&repo).is_downloaded());
    // One from another plan is no reason to leave it.
    let disk = local_storage(&engine.store, dir.path(), "other").await;
    let other = plan_on(&engine.store, dir.path(), &disk, "other", json!({})).await;
    let elsewhere = engine.turns(&other.id).share_first().await.of_a_download();
    let by_hand = run(&engine, FORGET, &repo, Some(&plan), Value::Null).await;
    assert_eq!(by_hand.status(), SUCCESS, "{}", by_hand.with_log());
    assert!(!by_hand.with_log()["log"].to_string().contains("left to the next backup"));
    drop(elsewhere);
    // The deletion waits for its turn when the restore is asked, and that one waits for the files.
    let files = engine.files_shared(&plan, &CancellationToken::new()).await.unwrap();
    let turn = engine.turns(&repo).share().await;
    let deletion = engine.submit(FORGET, &repo, None, "delayed", due).await.unwrap();
    while engine.turns(&repo).try_share().is_some() {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let restore = engine.submit(RESTORE, &repo, None, "manual", back).await.unwrap();
    drop(turn);
    left(&deletion, "Not deleted yet: a restore of this plan").await;
    drop(files);
    assert_eq!(soon(&restore).await.0, SUCCESS);
}

/// A download from the page may be left halfway in a browser for days: a prune that becomes due waits for its end,
/// and says so, while the backups of the plan go on.
#[tokio::test]
async fn a_download_left_halfway_stops_no_backup() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, repo, plan) = setup(dir.path()).await;
    assert_eq!(run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await.status(), SUCCESS);
    let download = engine.turns(&repo).share_first().await.of_a_download();
    let prune = engine.submit(PRUNE, &repo, None, "schedule", Value::Null).await.unwrap();
    while lock(&prune.state).phase != "waits_download" {
        assert_eq!(prune.status(), QUEUED, "{}", prune.with_log());
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    for _ in 0..2 {
        let backup = engine.submit(BACKUP, &repo, Some(&plan), "schedule", Value::Null).await;
        let (status, told) = soon(&backup.unwrap()).await;
        assert_eq!((status.as_str(), prune.status().as_str()), (SUCCESS, QUEUED), "{told}");
    }
    // Once it is over, what the prune waits for is an operation again, that one can see.
    let other = engine.turns(&repo).share().await;
    drop(download);
    while lock(&prune.state).phase == "waits_download" {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!((prune.status().as_str(), lock(&prune.state).phase.as_str()), (QUEUED, ""));
    drop(other);
    let (status, told) = soon(&prune).await;
    assert_eq!(status, SUCCESS, "{told}");
    let said = told["log"].to_string();
    assert_eq!(
        said.matches("Waiting for a download from this repository to end").count(),
        1,
        "{said}"
    );
}

/// Of what goes wrong on a cloud restic is told "500 Internal Server Error": the storage itself is asked why,
/// for the repository of a plan and for its copy. What it does not know stays as restic said it.
#[tokio::test]
async fn a_storage_is_asked_why_where_restic_does_not_know() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, repo, plan) = setup(dir.path()).await;
    engine.set_sources(
        Arc::new(crate::rclone::tests::fake_rclone(dir.path())),
        dir.path().join("staging"),
    );
    let fails = |command: &str, words: &str| std::fs::write(dir.path().join(format!("says-{command}")), words).unwrap();
    let relayed = "Fatal: unable to save snapshot: unexpected HTTP response (500): 500 Internal Server Error";
    let silent =
        "Fatal: unable to open repository: error talking HTTP to rclone: Get \"http://localhost/file-1\": deadline exceeded";
    for (host, user, code, says, relayed) in [
        (
            "tops-media.lan",
            "refused",
            "storage_auth",
            "The attempted logon is invalid.",
            relayed,
        ),
        (
            "noanswer.lan",
            "u",
            "storage_unreachable",
            "noanswer.lan:22: i/o timeout",
            silent,
        ),
        ("tops-media.lan", "u", "restic_failed", relayed, relayed),
    ] {
        fails("backup", relayed);
        let document = json!({"name": user, "kind": "rclone", "rclone_type": "smb", "options": {"host": host, "user": user}});
        let share = engine.store.save_storage(None, &document).await.unwrap().id;
        let on_share = plan_on(
            &engine.store,
            dir.path(),
            &share,
            &format!("media/{code}"),
            json!({"retries": 0}),
        )
        .await;
        let backup = async || {
            engine
                .submit(BACKUP, &on_share.id, Some(&on_share.id), "manual", Value::Null)
                .await
                .unwrap()
        };
        let op = backup().await;
        soon(&op).await;
        let row = op.row();
        assert_eq!(row.error_code.as_deref(), Some(code), "{row:?}");
        let error = row.error.unwrap();
        assert!(
            error.lines().next().unwrap().contains(says) && error.ends_with(relayed),
            "{error}"
        );
        // A check that was refused the list of the packs.
        let target = engine.store.target(engine.store.config().repo(&on_share.id).unwrap(), None);
        let (target, init, never) = (target.unwrap(), ["init".to_string()], CancellationToken::new());
        let made = engine.restic.run(&target, &init, None, None, None, false, &never);
        assert_eq!(made.await.unwrap().exit_code, 0);
        fails(
            "check",
            &format!("List(data) failed: {relayed}\nFatal: repository contains errors"),
        );
        let check = run(&engine, CHECK, &on_share.id, None, Value::Null).await;
        let why = if code == "restic_failed" { "check_incomplete" } else { code };
        assert_eq!(check.error_code().as_deref(), Some(why), "{:?}", check.with_log());
        // The words of any other failure are its own.
        fails("backup", "Fatal: something else");
        let other = backup().await;
        let (_, told) = soon(&other).await;
        assert_eq!(told["error_code"], "restic_failed");
        fails("backup", relayed);
    }
    // One that is tried again says why between a try and the next.
    let shares = engine.store.config();
    let refused = shares.storages.iter().find(|one| one.name == "refused").unwrap();
    let again = plan_on(&engine.store, dir.path(), &refused.id, "media/again", json!({"retries": 1})).await;
    let op = engine
        .submit(BACKUP, &again.id, Some(&again.id), "manual", Value::Null)
        .await
        .unwrap();
    let waits = async {
        while !op.with_log()["log"].to_string().contains("trying again in") {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(20), waits).await.unwrap();
    let log = op.with_log()["log"].to_string();
    assert!(log.contains("The attempted logon is invalid."), "{log}");
    op.cancel.cancel();
    // A copy there.
    std::fs::remove_file(dir.path().join("says-backup")).unwrap();
    fails("copy", relayed);
    let mut document = serde_json::to_value(shares.plan(&plan).unwrap()).unwrap();
    document["replicas"] = json!([{"storage": refused.id, "path": "media/copy"}]);
    engine.store.save_plan(Some(&plan), &document).await.unwrap();
    let (status, told) = soon(
        &engine
            .submit(BACKUP, &repo, Some(&plan), "manual", Value::Null)
            .await
            .unwrap(),
    )
    .await;
    let code = &told["summary"]["replicas"][0]["code"];
    assert_eq!((status.as_str(), code), (WARNING, &json!("storage_auth")), "{told}");
}

/// Files and folders of a storage that cannot be read there stop none of the others: a warning names them, and what was
/// here of them stays in the backups. Those that the plan leaves out are not missed. When far fewer files came than there
/// were, the retention waits; and with a storage that does not answer any more there is no backup.
#[tokio::test]
async fn what_a_storage_does_not_give_stops_nothing_else() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, _, _) = setup(dir.path()).await;
    let cloud = json!({"name": "Cloud", "kind": "rclone", "rclone_type": "b2"});
    let cloud = engine.store.save_storage(None, &cloud).await.unwrap().id;
    let photos = dir.path().join("remote/Photos");
    std::fs::create_dir_all(&photos).unwrap();
    for n in 0..12 {
        std::fs::write(photos.join(format!("{n}.jpg")), "x").unwrap();
    }
    engine.set_sources(
        Arc::new(fake_rclone_reading(dir.path(), &dir.path().join("remote"))),
        dir.path().join("staging"),
    );
    let disk = local_storage(&engine.store, dir.path(), "disk2").await;
    let extra = json!({"source": cloud, "source_path": "Photos", "retries": 0, "retention": {"keep_last": 2}});
    let plan = plan_on(&engine.store, dir.path(), &disk, "photos", extra).await;
    let target = engine
        .store
        .target(engine.store.config().repo(&plan.id).unwrap(), None)
        .unwrap();
    let never = CancellationToken::new();
    let made = engine
        .restic
        .run(&target, &["init".into()], None, None, None, false, &never)
        .await;
    assert_eq!(made.unwrap().exit_code, 0);
    let backup = async || run(&engine, BACKUP, &plan.id, Some(&plan.id), Value::Null).await.with_log();
    let kept = async || {
        let all = engine.restic.json(&target, &["snapshots"], &never).await.unwrap();
        let of_plan = all.as_array().unwrap().iter().filter(|one| !has_tag(one, CONFIG_TAG));
        of_plan.count()
    };
    let ended = |told: &Value| {
        (
            told["status"].clone(),
            told["error_code"].clone(),
            told["summary"]["total_files_processed"].clone(),
        )
    };
    assert_eq!(ended(&backup().await), (json!(SUCCESS), Value::Null, json!(12)));
    // One that was here is in the backup as it was; one that never was is not, nor is a whole folder. What is no more there
    // goes all the same.
    let staged = dir.path().join("staging").join(&plan.id);
    std::fs::write(staged.join("closed.jpg"), "as it was").unwrap();
    std::fs::rename(photos.join("0.jpg"), photos.join("closed.jpg")).unwrap();
    std::fs::create_dir(photos.join("closed-folder")).unwrap();
    std::fs::write(photos.join("new.jpg"), "new").unwrap();
    let told = backup().await;
    assert_eq!(
        ended(&told),
        (json!(WARNING), json!("backup_incomplete"), json!(13)),
        "{told}"
    );
    assert!(!staged.join("0.jpg").exists() && staged.join("closed.jpg").exists(), "{told}");
    let why = told["error"].as_str().unwrap();
    assert!(
        why.starts_with("Cannot download closed") && why.ends_with("permission denied (and 1 more)"),
        "{why}"
    );
    let log = told["log"].to_string();
    for item in ["closed-folder", "closed.jpg"] {
        assert_eq!(log.matches(&format!("Cannot download {item}: ")).count(), 1, "{log}");
    }
    assert_eq!(
        (told["summary"]["file_errors"].clone(), told["summary"]["lacks"].clone()),
        (json!(2), Value::Null)
    );
    // Of two with the same name one comes; and nothing is said of what is left out.
    let mut document = serde_json::to_value(&plan).unwrap();
    document["excludes"] = json!(["closed*"]);
    engine.store.save_plan(Some(&plan.id), &document).await.unwrap();
    assert_eq!(backup().await["status"], json!(SUCCESS));
    std::fs::write(photos.join("twice.jpg"), "one").unwrap();
    let told = backup().await;
    let same = "Cannot download twice.jpg: another one in the same folder has the same name";
    assert_eq!(
        (told["status"].clone(), told["error"].clone()),
        (json!(WARNING), json!(same)),
        "{told}"
    );
    std::fs::remove_file(photos.join("twice.jpg")).unwrap();
    // The retention went on until here. With the copy gone, and most files closed, it waits.
    assert_eq!(kept().await, 2);
    document["excludes"] = json!([]);
    engine.store.save_plan(Some(&plan.id), &document).await.unwrap();
    std::fs::remove_dir_all(&staged).unwrap();
    for n in 1..10 {
        std::fs::rename(photos.join(format!("{n}.jpg")), photos.join(format!("closed-{n}.jpg"))).unwrap();
    }
    for held in 3..6 {
        let told = backup().await;
        let lacks = (told["status"].clone(), told["summary"]["lacks"].clone(), kept().await);
        assert_eq!(lacks, (json!(WARNING), json!(true), held), "{told}");
    }
    // With another folder in its place none of the first stays in the copy, also when some of it cannot be read.
    let other = dir.path().join("remote/Other");
    std::fs::create_dir(&other).unwrap();
    for name in ["mine.txt", "closed.txt"] {
        std::fs::write(other.join(name), "x").unwrap();
    }
    document["source_path"] = json!("Other");
    engine.store.save_plan(Some(&plan.id), &document).await.unwrap();
    let told = backup().await;
    assert_eq!(
        told["error"],
        json!("Cannot download closed.txt: Open failed: permission denied"),
        "{told}"
    );
    let copy = std::fs::read_dir(&staged).unwrap();
    assert_eq!(copy.map(|one| one.unwrap().file_name()).collect::<Vec<_>>(), ["mine.txt"]);
    // How many files the first had is no matter of it, and the retention goes on.
    assert!(told["summary"].get("lacks").is_none() && kept().await == 2, "{told}");
    // When nothing at all can be read there is nothing to go on with.
    std::fs::create_dir(dir.path().join("remote/Closed")).unwrap();
    std::fs::write(dir.path().join("remote/Closed/closed.txt"), "x").unwrap();
    document["source_path"] = json!("Closed");
    engine.store.save_plan(Some(&plan.id), &document).await.unwrap();
    let told = backup().await;
    assert_eq!(
        (told["status"].clone(), told["error_code"].clone()),
        (json!(FAILED), json!("download_failed"))
    );
    document["source_path"] = json!("Photos");
    engine.store.save_plan(Some(&plan.id), &document).await.unwrap();
    // Off in the middle: that is no matter of some files.
    std::fs::write(dir.path().join("remote/away"), "").unwrap();
    let told = backup().await;
    assert_eq!(
        (told["status"].clone(), told["error_code"].clone()),
        (json!(FAILED), json!("download_failed"))
    );
    assert!(
        told["error"].as_str().unwrap().contains("connection refused") && kept().await == 2,
        "{told}"
    );
}

/// Where restic cannot remove its own lock, the log of the operation says what the login has to be allowed.
#[tokio::test]
async fn a_lock_that_stays_is_explained() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, repo, plan) = setup(dir.path()).await;
    let explained = async || {
        let op = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await;
        assert_eq!(op.status(), SUCCESS, "{}", op.with_log());
        let log = op.with_log()["log"].to_string();
        ["error while unlocking", "in the folder locks of a repository"].map(|words| log.matches(words).count())
    };
    assert_eq!(explained().await, [0, 0]);
    std::fs::write(dir.path().join("locks-stay"), "").unwrap();
    let [left, why] = explained().await;
    assert!(left > 0 && why == left, "{left} {why}");
}

/// A plan backing up a folder of a storage: downloaded into its local copy, the copy backed
/// up; an empty copy fails; a copy not kept is removed after the backup.
#[tokio::test]
async fn backs_up_a_storage_folder_through_a_local_copy() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, _, _) = setup(dir.path()).await;
    let cloud = engine
        .store
        .save_storage(None, &json!({"name": "Cloud", "kind": "rclone", "rclone_type": "b2"}))
        .await
        .unwrap()
        .id;
    let remote = dir.path().join("remote");
    std::fs::create_dir_all(remote.join("Photos/2024")).unwrap();
    std::fs::create_dir_all(remote.join("Empty")).unwrap();
    std::fs::write(remote.join("Photos/a.jpg"), "a").unwrap();
    std::fs::write(remote.join("Photos/2024/b.jpg"), "bb").unwrap();
    let staging = dir.path().join("staging");
    // Without sources set, a plan of a storage cannot run.
    let disk = local_storage(&engine.store, dir.path(), "disk2").await;
    let plan = plan_on(
        &engine.store,
        dir.path(),
        &disk,
        "photos",
        json!({"source": cloud, "source_path": "Photos", "retention": {"keep_last": 5}}),
    )
    .await;
    assert!(plan.paths.is_empty());
    let repo = engine.store.config().repo(&plan.id).unwrap().clone();
    engine
        .restic
        .run(
            &engine.store.target(&repo, None).unwrap(),
            &["init".into()],
            None,
            None,
            None,
            false,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    let op = run(&engine, BACKUP, &repo.id, Some(&plan.id), Value::Null).await;
    assert_eq!(op.error_code().as_deref(), Some("staging_invalid"));
    engine.set_sources(Arc::new(fake_rclone_reading(dir.path(), &remote)), staging.clone());
    assert_eq!(engine.staging(), Some(staging.as_path()));
    let op = run(&engine, BACKUP, &repo.id, Some(&plan.id), Value::Null).await;
    assert_eq!(op.status(), SUCCESS, "{:?}", op.with_log());
    let summary = op.row().summary.unwrap();
    assert_eq!(
        (summary["downloaded_files"].clone(), summary["total_files_processed"].clone()),
        (json!(2), json!(2))
    );
    // The room of an rclone storage: measured, then kept for SPACE_EVERY.
    engine.measure_space(&cloud).await;
    let space: Value = serde_json::from_str(&engine.history.get_meta(&format!("space:{cloud}")).unwrap().unwrap()).unwrap();
    assert_eq!((space["total"].clone(), space["free"].clone()), (json!(1000), json!(600)));
    engine
        .history
        .set_meta(
            &format!("space:{cloud}"),
            &json!({"free": 1, "at": history::now()}).to_string(),
        )
        .unwrap();
    engine.measure_space(&cloud).await;
    assert!(
        engine
            .history
            .get_meta(&format!("space:{cloud}"))
            .unwrap()
            .unwrap()
            .contains("\"free\":1")
    );
    // A local storage is not asked: the page reads its filesystem.
    engine.measure_space(&disk).await;
    assert!(engine.history.get_meta(&format!("space:{disk}")).unwrap().is_none());
    let copy = staging.join(&plan.id);
    assert_eq!(std::fs::read_to_string(copy.join("2024/b.jpg")).unwrap(), "bb");
    let log = op.with_log()["log"].to_string();
    assert!(log.contains("Downloading Cloud:/Photos into"), "{log}");
    // restic backs up the copy from inside it: its content is at the top of the snapshot.
    let snapshots = engine
        .restic
        .json(
            &engine.store.target(&repo, None).unwrap(),
            &["snapshots"],
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    let last = snapshots
        .as_array()
        .unwrap()
        .iter()
        .rev()
        .find(|s| s["tags"][0] == json!(plan.tag()))
        .unwrap();
    assert_eq!(last["paths"], json!(["."]));
    // The second run downloads only what changed.
    std::fs::write(remote.join("Photos/c.jpg"), "c").unwrap();
    let op = run(&engine, BACKUP, &repo.id, Some(&plan.id), Value::Null).await;
    assert_eq!(op.row().summary.unwrap()["downloaded_files"], 1);
    // An empty folder makes no snapshot: the retention would keep it in place of the good ones.
    let mut document = serde_json::to_value(&plan).unwrap();
    document["source_path"] = json!("Empty");
    engine.store.save_plan(Some(&plan.id), &document).await.unwrap();
    let op = run(&engine, BACKUP, &repo.id, Some(&plan.id), Value::Null).await;
    assert_eq!(op.error_code().as_deref(), Some("source_empty"));
    assert_eq!(lock(&op.state).row.attempt, 1);
    // A missing folder fails the download.
    document["source_path"] = json!("Gone");
    document["retries"] = json!(0);
    engine.store.save_plan(Some(&plan.id), &document).await.unwrap();
    let op = run(&engine, BACKUP, &repo.id, Some(&plan.id), Value::Null).await;
    assert_eq!(op.error_code().as_deref(), Some("download_failed"));
    // One that does not fit on the disk of the copies: it is this machine's that is full.
    std::fs::create_dir(remote.join("TooMuch")).unwrap();
    document["source_path"] = json!("TooMuch");
    engine.store.save_plan(Some(&plan.id), &document).await.unwrap();
    let op = run(&engine, BACKUP, &repo.id, Some(&plan.id), Value::Null).await;
    assert_eq!(op.error_code().as_deref(), Some("machine_full"));
    // A copy not kept is gone after the backup.
    document["source_path"] = json!("Photos");
    document["source_keep"] = json!(false);
    engine.store.save_plan(Some(&plan.id), &document).await.unwrap();
    let op = run(&engine, BACKUP, &repo.id, Some(&plan.id), Value::Null).await;
    assert_eq!(op.status(), SUCCESS, "{:?}", op.with_log());
    assert_eq!(op.row().summary.unwrap()["downloaded_files"], 3);
    assert!(!copy.exists());
    // One that becomes so while it waits for its turn does not keep a place while it asks for another.
    engine.store.save_settings(&json!({"max_concurrent": 1})).await.unwrap();
    engine.resize();
    let place = engine.slot(BACKUP, &[], &CancellationToken::new()).await.unwrap();
    let mut folders = document.clone();
    folders["source"] = json!("");
    folders["source_path"] = json!("");
    folders["paths"] = json!([dir.path().join("data/docs")]);
    engine.store.save_plan(Some(&plan.id), &folders).await.unwrap();
    let op = engine
        .submit(BACKUP, &repo.id, Some(&plan.id), "manual", Value::Null)
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    engine.store.save_plan(Some(&plan.id), &document).await.unwrap();
    drop(place);
    let (status, told) = soon(&op).await;
    assert_eq!(
        (status.as_str(), &told["summary"]["downloaded_files"]),
        (SUCCESS, &json!(3)),
        "{told}"
    );
    // A plan deleted, or back to folders of this machine, leaves no copy behind.
    std::fs::create_dir_all(&copy).unwrap();
    engine.tidy_copies(None).await;
    assert!(copy.exists());
    engine.tidy_copies(Some(&plan.id)).await;
    assert!(!copy.exists());
}

#[tokio::test]
async fn restores_into_a_new_folder() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, repo, plan) = setup(dir.path()).await;
    assert_eq!(run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await.status(), SUCCESS);
    let root = dir.path().join("restore").to_string_lossy().into_owned();
    let docs = dir.path().join("data/docs").to_string_lossy().into_owned();
    let op = run(
        &engine,
        RESTORE,
        &repo,
        None,
        json!({"snapshot": "latest", "paths": [docs], "root": root, "name": "back"}),
    )
    .await;
    assert_eq!(op.status(), SUCCESS, "{:?}", op.with_log());
    let restored = dir
        .path()
        .join("restore/back")
        .join(dir.path().join("data/docs/a.txt").strip_prefix("/").unwrap());
    assert_eq!(std::fs::read_to_string(restored).unwrap(), "hello");
    let again = run(
        &engine,
        RESTORE,
        &repo,
        None,
        json!({"snapshot": "latest", "paths": ["/"], "root": root, "name": "back"}),
    )
    .await;
    assert_eq!(again.error_code().as_deref(), Some("restore_exists"));
    let pattern = run(
        &engine,
        RESTORE,
        &repo,
        None,
        json!({"snapshot": "latest", "paths": ["/a*"], "root": root, "name": "x"}),
    )
    .await;
    // A name with pattern characters is asked for as itself; the snapshot holds none such.
    assert_eq!(pattern.error_code().as_deref(), Some("restore_nothing"));
}

/// With no room left, which disk is full: the storage, the one where the files of a restore go, or the
/// one of this machine where the working files are.
#[tokio::test]
async fn what_is_full_is_told() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, repo, plan) = setup(dir.path()).await;
    let mut document = serde_json::to_value(engine.store.config().plan(&plan).unwrap()).unwrap();
    document["retries"] = json!(0);
    engine.store.save_plan(Some(&plan), &document).await.unwrap();
    assert_eq!(run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await.status(), SUCCESS);
    let says = |command: &str, words: &str| std::fs::write(dir.path().join(format!("says-{command}")), words).unwrap();
    let code = async |kind: &str, params: Value| {
        let op = run(&engine, kind, &repo, Some(&plan), params).await;
        assert_eq!(op.status(), FAILED, "{}", op.with_log());
        op.error_code().unwrap()
    };
    let full = "Save(<lock/aa>) failed: write /repo/locks/aa-tmp-1: no space left on device";
    let root = dir.path().join("restore").to_string_lossy().into_owned();
    let back = json!({"snapshot": "latest", "paths": [dir.path().join("data/docs")], "root": root, "name": "back"});
    for (command, kind, params) in [
        ("backup", BACKUP, Value::Null),
        ("prune", PRUNE, Value::Null),
        ("forget", FORGET, Value::Null),
        ("ls", VERIFY, Value::Null),
        // Not even a lock can be written there.
        ("restore", RESTORE, back.clone()),
    ] {
        says(command, full);
        assert_eq!(code(kind, params).await, "storage_full", "{command}");
    }
    says(
        "backup",
        "Fatal: write /var/lib/quickrest/tmp/restic-temp-pack-1: no space left on device",
    );
    assert_eq!(code(BACKUP, Value::Null).await, "machine_full");
    let error = json!({"message": "write /back/a.txt: no space left on device"});
    let file = json!({"message_type": "error", "error": error, "during": "restore", "item": "/docs/a.txt"});
    says("restore", &format!("{file}\nFatal: There were 1 errors"));
    let mut again = back;
    again["name"] = json!("again");
    assert_eq!(code(RESTORE, again).await, "restore_full");
}

/// What is in a storage where nothing can be written any more, not even restic's lock, is restored all the same, tested,
/// prepared for a download and copied to another one. What has to write there fails at once, and says which of the two it is.
#[tokio::test]
async fn what_is_in_a_full_or_read_only_storage_is_restored() {
    let dir = tempfile::tempdir().unwrap();
    let (first, [main, copy], _) = plan_with_a_copy(dir.path()).await;
    let mut document = serde_json::to_value(first.store.config().plan(&main).unwrap()).unwrap();
    document["retries"] = json!(0);
    first.store.save_plan(Some(&main), &document).await.unwrap();
    let folder_of = |repo: &str| std::path::PathBuf::from(&first.store.config().repo(repo).unwrap().url);
    let refused = folder_of(&main).join("nothing-written");
    let docs = dir.path().join("data/docs");
    let root = dir.path().join("restore");
    for (kind, code) in [("full", "storage_full"), ("read-only", "storage_read_only")] {
        std::fs::write(&refused, kind).unwrap();
        // One that has seen nothing yet of that storage.
        let ((restic, commands), logs) = (fake_restic(dir.path()), LogBuffer::new(1000, false));
        let (store, tmp) = (Arc::clone(&first.store), dir.path().join("tmp"));
        let engine = Engine::new(store, Arc::new(restic), logs, "testhost", tmp, false);
        engine.set_archives(Arc::new(crate::archives::Archives::new(
            dir.path().join("downloads").join(kind),
        )));
        let back = json!({"snapshot": "latest", "paths": [docs], "root": root, "name": kind});
        let prepared = json!({"snapshot": "latest", "path": docs, "archive": "tar", "by": "ann"});
        for (what, params) in [(RESTORE, back), (VERIFY, Value::Null), (ARCHIVE, prepared)] {
            let op = engine.submit(what, &main, None, "manual", params).await.unwrap();
            let (status, told) = soon(&op).await;
            assert_eq!(status, SUCCESS, "{kind}, {what}: {told}");
        }
        let restored = root.join(kind).join(docs.join("a.txt").strip_prefix("/").unwrap());
        assert_eq!(std::fs::read_to_string(restored).unwrap(), "hello");
        let without = commands
            .lock()
            .unwrap()
            .iter()
            .filter(|line| line.contains(" --no-lock"))
            .count();
        assert_eq!(
            commands.lock().unwrap().len(),
            without + 1,
            "one try, the first: {commands:?}"
        );
        for what in [BACKUP, FORGET, PRUNE, CHECK] {
            let op = engine.submit(what, &main, Some(&main), "manual", Value::Null).await.unwrap();
            let (status, told) = soon(&op).await;
            assert_eq!(
                (status.as_str(), told["error_code"].as_str()),
                (FAILED, Some(code)),
                "{what}: {told}"
            );
        }
    }

    // A backup that takes the last bytes of its storage is copied all the same: from there, without a lock.
    std::fs::remove_file(&refused).unwrap();
    std::fs::write(dir.path().join("backup-fills"), "").unwrap();
    // Nobody read there just before, as when the copy before this one took an hour.
    std::fs::write(dir.path().join("says-stats"), "Fatal: no").unwrap();
    let op = run(&first, BACKUP, &main, Some(&main), Value::Null).await;
    let copies = op.row().summary.unwrap()["replicas"].clone();
    assert_eq!(copies, json!([{"repo": copy, "ok": true}]), "{}", op.with_log());
    let held = |repo: &str| {
        let data: Value = serde_json::from_slice(&std::fs::read(folder_of(repo).join("repo.json")).unwrap()).unwrap();
        let snapshots = data["snapshots"].as_array().unwrap().clone();
        snapshots
            .iter()
            .filter(|one| !one["tags"].to_string().contains(CONFIG_TAG))
            .count()
    };
    assert_eq!((held(&main), held(&copy)), (2, 2), "{}", op.with_log());
}

/// A restore where a disk or a share is not mounted would write on the disk under it: refused, with
/// nothing written, unless it was asked so. Known from fstab, and in place from the last good backup.
#[tokio::test]
async fn a_restore_does_not_fill_the_place_of_a_disk() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, repo, plan) = setup(dir.path()).await;
    let paths = crate::disks::tests::paths_in(dir.path());
    let (mountinfo, fstab) = (paths.mountinfo.clone(), paths.fstab.clone());
    engine.set_disks(Arc::new(crate::disks::Watch::new(paths)));
    let base = std::fs::canonicalize(dir.path()).unwrap();
    let at = |name: &str| base.join(name).to_string_lossy().into_owned();
    let (nas, docs) = (at("data/nas"), at("data/docs"));
    let mount = |mounts: &[(&str, &str, &str)]| std::fs::write(&mountinfo, mounted_now(mounts)).unwrap();
    std::fs::create_dir_all(format!("{nas}/photos")).unwrap();
    std::fs::write(format!("{nas}/photos/a.jpg"), "a").unwrap();
    let change = async |changes: Value| {
        let mut document = serde_json::to_value(engine.store.config().plan(&plan).unwrap()).unwrap();
        document.as_object_mut().unwrap().extend(changes.as_object().unwrap().clone());
        engine.store.save_plan(Some(&plan), &document).await.unwrap();
    };
    mount(&[(&nas, "nfs4", "nas:/share")]);
    change(json!({"paths": [at("data")]})).await;
    assert_eq!(run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await.status(), SUCCESS);
    // The share goes, and with it what was on it.
    mount(&[]);
    std::fs::remove_dir_all(format!("{nas}/photos")).unwrap();
    std::fs::remove_file(format!("{docs}/a.txt")).unwrap();
    let restore = async |what: Value| {
        let mut request = json!({"snapshot": "latest", "into": "in_place", "existing": "keep"});
        request.as_object_mut().unwrap().extend(what.as_object().unwrap().clone());
        let told = run(&engine, RESTORE, &repo, None, request).await.with_log();
        let text = |name: &str| told[name].as_str().unwrap_or_default().to_string();
        (text("error_code"), text("error"), told["log"].to_string())
    };
    let photo = format!("{nas}/photos/a.jpg");
    let there = |path: &str| std::path::Path::new(path).exists();
    let words = format!("nas:/share is not mounted at {nas}");
    // The folder in it, itself, and the one over it; not what is elsewhere.
    for path in [format!("{nas}/photos"), nas.clone(), at("data")] {
        let (code, error, _) = restore(json!({"paths": [path]})).await;
        assert_eq!(
            (code.as_str(), error.as_str()),
            ("restore_unmounted", words.as_str()),
            "{path}"
        );
    }
    assert!(!there(&format!("{nas}/photos")));
    assert_eq!(restore(json!({"paths": [docs]})).await.0, "");
    assert!(there(&format!("{docs}/a.txt")));
    // Asked so, it writes there, and its log says it.
    let (code, _, log) = restore(json!({"paths": [nas], "without_disk": true})).await;
    assert_eq!(code, "");
    assert!(
        there(&photo) && log.contains(&format!("{words}: written there all the same, as asked")),
        "{log}"
    );
    assert_eq!(log.matches("all the same").count(), 1, "{log}");
    // Another disk at that point is a new one: the files go on it.
    std::fs::remove_dir_all(format!("{nas}/photos")).unwrap();
    mount(&[(&nas, "ext4", "/dev/sdz1")]);
    let (code, _, log) = restore(json!({"paths": [nas]})).await;
    assert!(code.is_empty() && there(&photo) && !log.contains("not mounted"), "{log}");
    // A command of the plan before a restore may mount it; one that does not is no excuse, and what comes
    // after a restore runs all the same.
    std::fs::remove_dir_all(format!("{nas}/photos")).unwrap();
    mount(&[]);
    let (hooks, ended) = (dir.path().join("hooks"), dir.path().join("ended"));
    std::fs::set_permissions(&hooks, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(dir.path().join("mounted"), mounted_now(&[(&nas, "nfs4", "nas:/share")])).unwrap();
    let mounts = format!(
        "#!/bin/sh\ncp {} {}\n",
        dir.path().join("mounted").display(),
        mountinfo.display()
    );
    program(&hooks.join("mount.sh"), &mounts);
    program(&hooks.join("nothing.sh"), "#!/bin/sh\n");
    program(&hooks.join("after.sh"), &format!("#!/bin/sh\ntouch {}\n", ended.display()));
    change(json!({"hooks": {"restore_before": "nothing.sh", "restore_after": "after.sh"}})).await;
    let (code, _, log) = restore(json!({"paths": [nas]})).await;
    assert!(code == "restore_unmounted" && ended.exists() && !there(&photo), "{log}");
    change(json!({"hooks": {"restore_before": "mount.sh"}})).await;
    assert_eq!(restore(json!({"paths": [nas]})).await.0, "");
    assert!(there(&photo));
    // A folder one chooses, or a new one: as fstab says, though it may be away.
    mount(&[]);
    let (chosen, new) = (at("inplace"), at("restore"));
    std::fs::write(
        &fstab,
        format!("UUID=a {chosen} ext4 nofail 0 0\nUUID=b {new} ext4 noauto 0 0\n"),
    )
    .unwrap();
    let folder = format!("{chosen}/here");
    let into_folder = json!({"paths": [docs], "into": "folder", "folder": folder});
    let (code, error, _) = restore(into_folder.clone()).await;
    assert_eq!(
        (code.as_str(), error),
        ("restore_unmounted", format!("UUID=a is not mounted at {chosen}"))
    );
    let into_new = json!({"paths": [docs], "into": "new", "root": new, "name": "back", "existing": null});
    let (code, error, _) = restore(into_new.clone()).await;
    assert_eq!(
        (code.as_str(), error),
        ("restore_unmounted", format!("UUID=b is not mounted at {new}"))
    );
    assert!(!there(&folder) && !there(&format!("{new}/back")), "nothing is made");
    mount(&[(&chosen, "ext4", "/dev/sdx1"), (&new, "ext4", "/dev/sdy1")]);
    assert_eq!(
        (restore(into_folder).await.0, restore(into_new).await.0),
        (String::new(), String::new())
    );
    // With nothing of the plan there but the empty folder of the share, asked so with a backup first: there
    // is nothing to back up, nor that the restore could take away.
    mount(&[(&nas, "nfs4", "nas:/share")]);
    change(json!({"paths": [nas], "hooks": {}})).await;
    let made = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await;
    assert_eq!(made.status(), SUCCESS, "{:?}", made.with_log());
    let snapshot = made.row().summary.unwrap()["snapshot_id"].clone();
    std::fs::remove_dir_all(format!("{nas}/photos")).unwrap();
    mount(&[]);
    let first = json!({"paths": [nas], "snapshot": snapshot, "without_disk": true, "backup_first": true});
    let (code, _, log) = restore(first).await;
    assert!(code.is_empty() && there(&photo), "{log}");
    let empty = format!("Nothing to back up first: {nas} is empty, and nas:/share is not mounted there");
    assert!(log.contains(&empty), "{log}");
}

/// A restore that cannot write a file says which one and why, in its log and in its reason, in words.
/// Not for root, who writes it.
#[tokio::test]
async fn what_cannot_be_restored_is_named() {
    if nix::unistd::geteuid().is_root() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (engine, repo, plan) = setup(dir.path()).await;
    let docs = dir.path().join("data/docs");
    let names = ["a.txt", "b.txt", "c.txt"];
    for name in names {
        std::fs::write(docs.join(name), "x").unwrap();
    }
    assert_eq!(run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await.status(), SUCCESS);
    let mode = |mode: u32| std::fs::set_permissions(&docs, std::fs::Permissions::from_mode(mode)).unwrap();
    for name in names {
        std::fs::remove_file(docs.join(name)).unwrap();
    }
    mode(0o555);
    let back = json!({"snapshot": "latest", "paths": [docs], "into": "in_place", "existing": "keep"});
    let told = run(&engine, RESTORE, &repo, None, back).await.with_log();
    mode(0o755);
    assert_eq!(told["status"], FAILED, "{told}");
    // Of the first one, and how many more: the last lines of restic are of what came of it.
    let reason = told["error"].as_str().unwrap();
    let there = format!(": open {}/", docs.display());
    assert!(reason.starts_with("Cannot restore /") && reason.contains(&there), "{reason}");
    assert!(reason.ends_with(".txt: permission denied (and 2 more)"), "{reason}");
    let log = told["log"].as_array().unwrap().iter().filter_map(Value::as_str);
    let said = log.filter(|line| line.starts_with("Cannot restore /") && line.ends_with(".txt: permission denied"));
    assert_eq!(said.count(), 3, "{told}");
}

/// A file that cannot be written in one folder keeps no other folder from being restored; the restore failed all the
/// same, and says which one it is. Not for root, who writes it.
#[tokio::test]
async fn the_other_folders_are_restored_all_the_same() {
    if nix::unistd::geteuid().is_root() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (engine, repo, plan) = setup(dir.path()).await;
    let base = dir.path().join("data/docs");
    // Each in a folder of its own: restic runs once for each.
    let folders = ["one", "two", "three"].map(|name| base.join(name).join("inner"));
    for folder in &folders {
        std::fs::create_dir_all(folder).unwrap();
        std::fs::write(folder.join("a.txt"), "x").unwrap();
    }
    assert_eq!(run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await.status(), SUCCESS);
    for folder in &folders {
        std::fs::remove_file(folder.join("a.txt")).unwrap();
    }
    let mode = |mode: u32| std::fs::set_permissions(&folders[0], std::fs::Permissions::from_mode(mode)).unwrap();
    mode(0o555);
    let back = json!({"snapshot": "latest", "paths": folders, "into": "in_place", "existing": "keep"});
    let told = run(&engine, RESTORE, &repo, None, back.clone()).await.with_log();
    let there = || folders.each_ref().map(|folder| folder.join("a.txt").exists());
    let ended = (&told["status"], &told["error_code"], there());
    assert_eq!(
        ended,
        (&json!(FAILED), &json!("restore_unwritten"), [false, true, true]),
        "{told}"
    );
    let reason = format!("open {}/a.txt: permission denied", folders[0].display());
    assert!(told["error"].as_str().unwrap().ends_with(&reason), "{told}");
    // Restic counts the one that it could not write as written: no numbers, then.
    assert!(told["summary"].get("files_restored").is_none(), "{told}");
    // Once the disk is full it ends there, and says so: the others are not in their place then.
    for folder in &folders[1..] {
        std::fs::remove_file(folder.join("a.txt")).unwrap();
    }
    std::os::unix::fs::symlink("/dev/full", folders[1].join("a.txt")).unwrap();
    let told = run(&engine, RESTORE, &repo, None, back).await.with_log();
    mode(0o755);
    let ended = (&told["status"], &told["error_code"], there()[2]);
    assert_eq!(ended, (&json!(FAILED), &json!("restore_full"), false), "{told}");
}

/// Onto a disk that keeps neither owners nor permissions nor links the files are restored, all of them: a warning, which names
/// what is missing. What is wrong with a file itself is a failure, as is a link that is all there was to restore.
#[tokio::test]
async fn a_disk_that_keeps_no_owners_has_the_files() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, repo, plan) = setup(dir.path()).await;
    for name in ["b.txt", "whole"] {
        std::fs::write(dir.path().join("data/docs").join(name), "x").unwrap();
    }
    assert_eq!(run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await.status(), SUCCESS);
    let docs = dir.path().join("data/docs");
    let root = dir.path().join("restore");
    let (mine, no_link) = ("Cannot restore all that goes with /", "Cannot restore /");
    let (ok, wrong) = ((WARNING, "restore_bare"), (FAILED, "restore_unwritten"));
    for (at, (said, begins, ends)) in [
        ("lchown {}: operation not permitted", mine, ok),
        ("xattr.LSet {} user.note: no space left on device", mine, ok),
        ("xattr.LRemove {} system.posix_acl_access: operation not permitted", mine, ok),
        ("failed to restore timestamp of \"{}\": permission denied", mine, ok),
        ("symlink a.txt {}: operation not supported", no_link, ok),
        // What restic says too of a file that it could not open, one made immutable: it is as it was.
        ("chmod {}: operation not permitted", no_link, wrong),
        // The disk broke, or the file is gone again; nor is a link that may not be made there one that cannot be.
        ("lchown {}: input/output error", no_link, wrong),
        ("lchown {}: no such file or directory", no_link, wrong),
        ("symlink a.txt {}: permission denied", no_link, wrong),
        ("link a.txt {}: operation not permitted", no_link, wrong),
    ]
    .into_iter()
    .enumerate()
    {
        std::fs::write(dir.path().join("bare"), said).unwrap();
        let name = format!("back-{at}");
        let back = json!({"snapshot": "latest", "paths": [docs], "root": root, "name": name});
        let told = run(&engine, RESTORE, &repo, None, back).await.with_log();
        let ended = (
            told["status"].as_str().unwrap(),
            told["error_code"].as_str().unwrap_or_default(),
        );
        assert_eq!(ended, ends, "{said}: {told}");
        let reason = told["error"].as_str().unwrap();
        assert!(
            reason.starts_with(begins) && reason.ends_with(" (and 1 more)"),
            "{said}: {reason}"
        );
        let log = told["log"].as_array().unwrap().iter().filter_map(Value::as_str);
        assert_eq!(log.filter(|line| line.starts_with(begins)).count(), 2, "{said}: {told}");
        let made = root.join(&name).join(docs.strip_prefix("/").unwrap());
        let is_link = said.contains("link a.txt ");
        assert!(
            ["a.txt", "b.txt"].iter().all(|name| made.join(name).exists() != is_link),
            "{said}"
        );
    }
    // An attribute that NFS, or SELinux, gives to each file: it has all that the backup has, and is there though restic counts
    // it among none.
    for (name, said) in [
        ("nfs", "xattr.LRemove {} system.nfs4_acl: invalid argument"),
        ("selinux", "xattr.LRemove {} security.selinux: permission denied"),
    ] {
        std::fs::write(dir.path().join("bare"), said).unwrap();
        for (path, many) in [(docs.clone(), 2), (docs.join("a.txt"), 1)] {
            let back = json!({"snapshot": "latest", "paths": [path], "root": root, "name": format!("{name}-{many}")});
            let told = run(&engine, RESTORE, &repo, None, back).await.with_log();
            assert_eq!(
                (&told["status"], &told["error_code"]),
                (&json!(SUCCESS), &Value::Null),
                "{told}"
            );
            let left = format!("Left to each of {many} files and folders: ");
            assert!(told["log"].to_string().contains(&left), "{told}");
        }
    }
    std::fs::write(dir.path().join("bare"), "symlink b.txt {}: operation not permitted").unwrap();
    let alone = json!({"snapshot": "latest", "paths": [docs.join("a.txt")], "root": root, "name": "alone"});
    let told = run(&engine, RESTORE, &repo, None, alone).await.with_log();
    assert_eq!(
        (&told["status"], &told["error_code"]),
        (&json!(FAILED), &json!("restore_unwritten")),
        "{told}"
    );
    assert!(
        told["error"].as_str().unwrap().ends_with("a.txt: operation not permitted"),
        "{told}"
    );
}

/// A file, and a folder, that had other capital letters in their names when they were backed up are still the same on a disk with
/// FAT. Going back to the backup there deletes none of them, and all that is newer.
#[tokio::test]
async fn real_fat_has_the_same_by_another_name() {
    let Ok(fat) = std::env::var("QUICKREST_TEST_FAT") else {
        println!("QUICKREST_TEST_FAT is not set: no real disk with FAT to test with");
        return;
    };
    let (dir, fat) = (tempfile::tempdir().unwrap(), tempfile::tempdir_in(fat).unwrap());
    let mut roots = store_in(dir.path()).roots;
    for root in [&mut roots.backup, &mut roots.inplace] {
        root.push(fat.path().to_string_lossy().into_owned());
    }
    let (engine, _, _) = setup_with(dir.path(), store_with(dir.path(), roots)).await;
    let (docs, store) = (fat.path().join("docs"), Arc::clone(&engine.store));
    let write = |files: &[(&str, &str)]| {
        let _ = std::fs::remove_dir_all(&docs);
        for (name, text) in files {
            std::fs::create_dir_all(docs.join(name).parent().unwrap()).unwrap();
            std::fs::write(docs.join(name), text).unwrap();
        }
    };
    write(&[("Note.txt", "then"), ("Sub/one.txt", "then"), ("same.txt", "then")]);
    let disk = store.config().storages[0].id.clone();
    let plan = plan_on(&store, dir.path(), &disk, "stick", json!({"paths": [docs]})).await.id;
    let target = store.target(store.config().repo(&plan).unwrap(), None).unwrap();
    let never = CancellationToken::new();
    let made = engine
        .restic
        .run(&target, &["init".into()], None, None, None, false, &never)
        .await;
    assert_eq!(made.unwrap().exit_code, 0);
    let backup = run(&engine, BACKUP, &plan, Some(&plan), Value::Null).await;
    assert_eq!(backup.status(), SUCCESS, "{:?}", backup.with_log());
    write(&[
        ("note.txt", "since"),
        ("sub/one.txt", "since"),
        ("sub/new.txt", "since"),
        ("same.txt", "since"),
        ("new.txt", "since"),
    ]);
    let back = json!({"snapshot": "latest", "paths": [docs], "into": "in_place", "existing": "rollback"});
    let told = run(&engine, RESTORE, &plan, None, back).await.with_log();
    assert_eq!(
        (&told["status"], &told["error_code"]),
        (&json!(SUCCESS), &Value::Null),
        "{told}"
    );
    let held = |name: &str| std::fs::read_to_string(docs.join(name)).ok();
    for name in ["Note.txt", "Sub/one.txt", "same.txt"] {
        assert_eq!(held(name).as_deref(), Some("then"), "{name}: {told}");
    }
    assert!(held("new.txt").is_none() && held("sub/new.txt").is_none(), "{told}");
    let lines = told["log"].as_array().unwrap().iter().filter_map(Value::as_str);
    let kept = lines.filter(|line| line.starts_with("Not deleted, for the snapshot has it with other capital letters: "));
    assert_eq!(kept.count(), 2, "{told}");
}

/// A restore onto a disk that takes what it is given and loses it, as a share that is full: it fails, though restic says that all
/// went well. QUICKREST_TEST_LOSES names a folder on such a disk (CONTRIBUTING.md).
#[tokio::test]
async fn real_loser_fails_a_restore() {
    let Ok(loses) = std::env::var("QUICKREST_TEST_LOSES") else {
        println!("QUICKREST_TEST_LOSES is not set: no disk that loses what it is given to test with");
        return;
    };
    let (dir, loses) = (tempfile::tempdir().unwrap(), tempfile::tempdir_in(loses).unwrap());
    let mut roots = store_in(dir.path()).roots;
    roots.restore.push(loses.path().to_string_lossy().into_owned());
    let (engine, repo, plan) = setup_with(dir.path(), store_with(dir.path(), roots)).await;
    let docs = dir.path().join("data/docs");
    for name in ["one", "two"] {
        std::fs::write(docs.join(name), crate::random::bytes(20 << 20)).unwrap();
    }
    assert_eq!(run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await.status(), SUCCESS);
    for (root, ended) in [(dir.path().join("restore"), SUCCESS), (loses.path().to_path_buf(), FAILED)] {
        let params = json!({"snapshot": "latest", "paths": [docs], "root": root, "name": "back"});
        let told = run(&engine, RESTORE, &repo, None, params).await.with_log();
        assert_eq!(told["status"], json!(ended), "{told}");
        if ended == FAILED {
            let code = told["error_code"].as_str().unwrap();
            assert!(["restore_full", "restore_lost"].contains(&code), "{told}");
            assert!(told["error"].as_str().unwrap().contains(": "), "{told}");
        }
    }
}

/// Of two files whose names differ by a capital letter alone a disk with FAT keeps one. A restore onto it says which are not
/// there; onto another disk, where both are, there is nothing to say. QUICKREST_TEST_FAT names a folder on a real one that
/// who runs the test may write in (CONTRIBUTING.md).
#[tokio::test]
async fn real_fat_has_one_file_of_two() {
    let dir = tempfile::tempdir().unwrap();
    let fat = std::env::var("QUICKREST_TEST_FAT")
        .ok()
        .map(|fat| tempfile::tempdir_in(fat).unwrap());
    let plain = store_in(dir.path());
    let mut roots = plain.roots.clone();
    drop(plain);
    roots
        .restore
        .extend(fat.as_ref().map(|fat| fat.path().to_string_lossy().into_owned()));
    let (engine, repo, plan) = setup_with(dir.path(), store_with(dir.path(), roots)).await;
    let docs = dir.path().join("data/docs");
    std::fs::create_dir_all(docs.join("Sub")).unwrap();
    std::fs::create_dir_all(docs.join("sub")).unwrap();
    for name in ["Note.txt", "note.txt", "Sub/same", "sub/same", "sub/other"] {
        std::fs::write(docs.join(name), name).unwrap();
    }
    assert_eq!(run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await.status(), SUCCESS);
    let back = async |root: &std::path::Path| {
        let params = json!({"snapshot": "latest", "paths": [docs], "root": root, "name": "back"});
        run(&engine, RESTORE, &repo, None, params).await.with_log()
    };
    let told = back(&dir.path().join("restore")).await;
    assert_eq!(
        (&told["status"], &told["error_code"]),
        (&json!(SUCCESS), &Value::Null),
        "{told}"
    );
    let Some(fat) = fat else {
        println!("QUICKREST_TEST_FAT is not set: no real disk with FAT to test with");
        return;
    };
    // It is known by the first name that has a letter, however deep that is.
    let deep = fat.path().join("2026/12/31");
    std::fs::create_dir_all(&deep).unwrap();
    std::fs::write(deep.join("a"), "").unwrap();
    assert!(crate::samename::merges(&fat.path().join("2026")));
    let told = back(fat.path()).await;
    assert_eq!(
        (&told["status"], &told["error_code"]),
        (&json!(WARNING), &json!("restore_merged")),
        "{told}"
    );
    let reason = told["error"].as_str().unwrap();
    assert!(
        reason.to_lowercase().contains("/note.txt, ") && reason.to_lowercase().ends_with("/sub/same"),
        "{told}"
    );
    let lines = told["log"].as_array().unwrap().iter().filter_map(Value::as_str);
    assert_eq!(
        lines
            .filter(|line| line.starts_with("The disk took another file for this one: "))
            .count(),
        2,
        "{told}"
    );
}

/// The restic of the engine that QUICKREST_TEST_ENGINE names, when it names one (CONTRIBUTING.md), with its cache in dir.
fn real_restic(dir: &std::path::Path) -> Option<Restic> {
    let binary = std::env::var("QUICKREST_TEST_ENGINE").ok()?;
    let folder = |name: &str| dir.join(name).to_string_lossy().into_owned();
    let env = [("HOME", folder("home")), ("RESTIC_CACHE_DIR", folder("cache"))];
    let env = env.map(|(name, value)| (name.to_string(), value));
    Some(Restic::new(&binary, env.into_iter().collect(), Arc::new(|_: &str| {})).engine())
}

/// A restore that keeps what is there changes none of it, and what comes back is as in the backup: a file by its other names
/// too, when one of them is kept. What stands where the backup has a folder is named, and nothing is restored. With the
/// engine that QUICKREST_TEST_ENGINE names, when there is one (CONTRIBUTING.md).
#[tokio::test]
async fn real_engine_keeps_what_is_there() {
    use std::os::unix::fs::MetadataExt as _;
    const THEN: u64 = 1_600_000_000;
    let dir = tempfile::tempdir().unwrap();
    let restic = real_restic(dir.path()).unwrap_or_else(|| fake_restic(dir.path()).0);
    let (engine, repo, plan) = setup_by(dir.path(), store_in(dir.path()), restic).await;
    let docs = dir.path().join("data/docs");
    let write = |name: &str, text: &str, time: u64| {
        let path = docs.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, text).unwrap();
        let file = std::fs::File::options().write(true).open(&path).unwrap();
        file.set_modified(std::time::UNIX_EPOCH + Duration::from_secs(time)).unwrap();
    };
    let link = |from: &str, to: &str| std::fs::hard_link(docs.join(from), docs.join(to)).unwrap();
    let held = |name: &str| std::fs::read_to_string(docs.join(name)).ok();
    let found = |name: &str| std::fs::symlink_metadata(docs.join(name)).unwrap();
    std::fs::remove_dir_all(&docs).unwrap();
    write("notes/n.txt", "then", THEN);
    for (name, others) in [
        ("one", &["one [2]", "zz/one 3"][..]),
        ("same", &["same 1", "same 2"]),
        ("two", &["two 2"]),
        ("gone", &["gone 2"]),
    ] {
        write(name, "then", THEN);
        std::fs::create_dir_all(docs.join("zz")).unwrap();
        for other in others {
            link(name, other);
        }
    }
    assert_eq!(run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await.status(), SUCCESS);
    let back = async |path: &std::path::Path, existing: &str| {
        let params = json!({"snapshot": "latest", "paths": [path], "into": "in_place", "existing": existing});
        run(&engine, RESTORE, &repo, None, params).await.with_log()
    };
    let said = |told: &Value, words: &str| {
        let lines = told["log"].as_array().unwrap().iter().filter_map(Value::as_str);
        lines
            .filter(|line| line.starts_with(words))
            .map(str::to_string)
            .collect::<Vec<_>>()
    };
    for existing in ["keep", "newer"] {
        std::fs::remove_dir_all(&docs).unwrap();
        write("one", "since", THEN + 1000);
        write("same", "then", THEN);
        write("same 1", "since", THEN + 1000);
        write("two", "since", THEN + 1000);
        write("two 2", "before", THEN - 1000);
        let told = back(&docs, existing).await;
        let ended = (&told["status"], &told["error_code"]);
        assert_eq!(ended, (&json!(SUCCESS), &Value::Null), "{existing}: {told}");
        // What is there is as it was, and is no other name of what came back.
        for name in ["one", "two"] {
            let found = found(name);
            assert_eq!(
                (held(name).as_deref(), found.nlink()),
                (Some("since"), 1),
                "{existing}: {told}"
            );
            assert_eq!(found.mtime(), (THEN + 1000).cast_signed(), "{existing}: {told}");
        }
        for name in ["one [2]", "zz/one 3", "same 2", "notes/n.txt"] {
            assert_eq!(held(name).as_deref(), Some("then"), "{existing}, {name}: {told}");
        }
        assert_eq!(found("one [2]").ino(), found("zz/one 3").ino(), "{existing}: {told}");
        assert_eq!(found("same").ino(), found("same 2").ino(), "{existing}: {told}");
        assert_eq!(found("gone").ino(), found("gone 2").ino(), "{existing}: {told}");
        let (second, by_themselves) = if existing == "keep" { ("before", 2) } else { ("then", 3) };
        assert_eq!(held("two 2").as_deref(), Some(second), "{existing}: {told}");
        let words = "Restored by itself, for it is another name of a file that is kept as it is here: /";
        assert_eq!(said(&told, words).len(), by_themselves, "{existing}: {told}");
    }
    // A file where the backup has a folder, and a link there: for the folder, and for a file in it.
    for (existing, linked) in [("keep", false), ("newer", true)] {
        std::fs::remove_dir_all(&docs).unwrap();
        write("notes", "mine", THEN);
        if linked {
            std::fs::rename(docs.join("notes"), docs.join("mine")).unwrap();
            std::os::unix::fs::symlink("mine", docs.join("notes")).unwrap();
        }
        for asked in [docs.clone(), docs.join("notes/n.txt")] {
            let told = back(&asked, existing).await;
            let ended = (&told["status"], &told["error_code"]);
            assert_eq!(ended, (&json!(FAILED), &json!("in_the_way")), "{told}");
            assert!(told["error"].as_str().unwrap().ends_with("/docs/notes"), "{told}");
            assert_eq!(
                (held("notes").as_deref(), found("notes").is_symlink()),
                (Some("mine"), linked),
                "{told}"
            );
            assert_eq!(held("one"), None, "{told}");
        }
    }
    // Not where the restore leaves all as it is, as a repository there.
    let asked = json!({"snapshot": "latest", "paths": [docs], "into": "in_place", "existing": "keep"});
    let asked = restoring::Request::parse(&asked).unwrap();
    let folder = docs.to_string_lossy().into_owned();
    let of = engine.store.config().repo(&repo).unwrap().clone();
    let (target, never) = (engine.store.target(&of, None).unwrap(), CancellationToken::new());
    for (apart, ended) in [(vec![format!("{folder}/notes")], "ok"), (Vec::new(), "in_the_way")] {
        let run = restoring::Run {
            target: folder.clone(),
            subfolder: folder.clone(),
            apart,
            ..restoring::Run::default()
        };
        let looked = engine.keeps_what_is_there(&target, &plan, &asked, &[run], &never).await;
        assert_eq!(looked.map_or_else(|err| err.code().to_string(), |_| "ok".into()), ended);
    }
}

/// A restore that keeps what is there changes nothing of the folders that are there either: who may do what in them, and their
/// time where nothing came back into them. One that makes all as it was in the backup gives them what they had then. What it
/// says that it wrote is what came back. With the engine that QUICKREST_TEST_ENGINE names, when there is one.
#[tokio::test]
async fn real_engine_leaves_the_folders_as_they_are() {
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
    const THEN: u64 = 1_600_000_000;
    let dir = tempfile::tempdir().unwrap();
    let restic = real_restic(dir.path()).unwrap_or_else(|| fake_restic(dir.path()).0);
    let (engine, repo, plan) = setup_by(dir.path(), store_in(dir.path()), restic).await;
    let docs = dir.path().join("data/docs");
    std::fs::remove_dir_all(&docs).unwrap();
    for name in ["shared/inner", "other", "gone/inner"] {
        std::fs::create_dir_all(docs.join(name)).unwrap();
        std::fs::write(docs.join(name).join("file"), "then").unwrap();
    }
    std::fs::write(docs.join("shared/file"), "then").unwrap();
    let have = |names: &[&str], mode: u32, time: u64| {
        // Those in another first: its time is that of the last thing made in it.
        for name in names {
            let folder = std::fs::File::open(docs.join(name)).unwrap();
            folder.set_permissions(std::fs::Permissions::from_mode(mode)).unwrap();
            folder
                .set_modified(std::time::UNIX_EPOCH + Duration::from_secs(time))
                .unwrap();
        }
    };
    let found = |name: &str| {
        let found = std::fs::metadata(docs.join(name)).unwrap();
        (found.mode() & 0o7777, found.mtime().cast_unsigned())
    };
    have(&["gone/inner", "gone", "shared/inner", "shared", "other", "."], 0o755, THEN);
    assert_eq!(run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await.status(), SUCCESS);
    for (existing, stay) in [("keep", true), ("newer", true), ("replace", false)] {
        std::fs::remove_dir_all(docs.join("gone")).unwrap();
        std::fs::remove_file(docs.join("shared/inner/file")).unwrap();
        have(&["shared/inner", "shared", "other", "."], 0o700, THEN + 1000);
        let params = json!({"snapshot": "latest", "paths": [docs], "into": "in_place", "existing": existing});
        let told = run(&engine, RESTORE, &repo, None, params).await.with_log();
        assert_eq!(
            (&told["status"], &told["error_code"]),
            (&json!(SUCCESS), &Value::Null),
            "{existing}: {told}"
        );
        assert!(docs.join("shared/inner/file").is_file(), "{existing}: {told}");
        // What was not there is as in the backup, whatever was asked.
        assert_eq!(
            (found("gone"), found("gone/inner")),
            ((0o755, THEN), (0o755, THEN)),
            "{existing}"
        );
        let as_it_was = if stay { (0o700, THEN + 1000) } else { (0o755, THEN) };
        assert_eq!((found("shared"), found("other")), (as_it_was, as_it_was), "{existing}");
        // Two things came back: a file into the one, a folder into the other.
        for name in ["shared/inner", "."] {
            let (mode, time) = found(name);
            assert_eq!(mode, as_it_was.0, "{existing}, {name}");
            assert_eq!(time > THEN + 2000, stay, "{existing}, {name}: {time}");
        }
        // Two files and two folders; and the four that were there, when they were written to.
        let wrote = if stay { 4 } else { 8 };
        assert_eq!(told["summary"]["files_restored"], json!(wrote), "{existing}: {told}");
    }
}

/// So it is with a folder on the way to what comes back, in one that was chosen for the restore, also where nothing else of it is
/// there. One that cannot be given back what it had is named, with a warning: the files are in their place all the same.
#[tokio::test]
async fn a_folder_on_the_way_stays_as_it_is() {
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
    let dir = tempfile::tempdir().unwrap();
    let (engine, repo, plan) = setup(dir.path()).await;
    let docs = dir.path().join("data/docs");
    let mode =
        |path: &std::path::Path, mode: u32| std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    mode(docs.parent().unwrap(), 0o755);
    assert_eq!(run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await.status(), SUCCESS);
    let chosen = dir.path().join("data/chosen");
    let above = chosen.join(docs.parent().unwrap().strip_prefix("/").unwrap());
    std::fs::create_dir_all(&above).unwrap();
    mode(&above, 0o700);
    let back = json!({"snapshot": "latest", "paths": [docs], "into": "folder", "folder": chosen, "full_paths": true, "existing": "keep"});
    let told = run(&engine, RESTORE, &repo, None, back.clone()).await.with_log();
    assert_eq!(told["status"], json!(SUCCESS), "{told}");
    assert!(above.join("docs/a.txt").is_file(), "{told}");
    assert_eq!(above.metadata().unwrap().mode() & 0o7777, 0o700, "{told}");
    // The file and its folder; not those above it, which were there.
    assert_eq!(told["summary"]["files_restored"], json!(2), "{told}");
    if nix::unistd::geteuid().is_root() {
        println!("Nothing is closed to root: no folder that cannot be given back what it had");
        return;
    }
    // Closed in the backup to its own owner, whom this test is.
    let place = std::path::PathBuf::from(engine.store.config().repo(&repo).unwrap().url.clone()).join("repo.json");
    let mut data: Value = serde_json::from_slice(&std::fs::read(&place).unwrap()).unwrap();
    for snapshot in data["snapshots"].as_array_mut().unwrap() {
        if snapshot["folders"].get(docs.to_str().unwrap()).is_some() {
            snapshot["folders"][docs.to_str().unwrap()] = json!([0o300, 0]);
        }
    }
    std::fs::write(&place, data.to_string()).unwrap();
    std::fs::remove_file(above.join("docs/a.txt")).unwrap();
    let told = run(&engine, RESTORE, &repo, None, back).await.with_log();
    mode(&above.join("docs"), 0o755);
    let ended = (&told["status"], &told["error_code"]);
    assert_eq!(ended, (&json!(WARNING), &json!("restore_folders")), "{told}");
    assert!(above.join("docs/a.txt").is_file(), "{told}");
    let named = format!("{}: Permission denied", above.join("docs").display());
    assert!(told["error"].as_str().unwrap().starts_with(&named), "{told}");
    assert!(
        told["log"]
            .to_string()
            .contains(&format!("the permissions that it had: {named}")),
        "{told}"
    );
}

/// A folder that is to be as it was then has its own permissions again too, and not only what is in it: one that is rolled back,
/// and one that is a root of the restores itself, from which restic starts. Nothing changes of the folder above it, and nothing of
/// it is touched where what is there stays. With the engine that QUICKREST_TEST_ENGINE names, when there is one.
#[tokio::test]
async fn real_engine_gives_a_folder_its_own() {
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
    for is_root in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let docs = dir.path().join("data/docs");
        let restic = real_restic(dir.path()).unwrap_or_else(|| fake_restic(dir.path()).0);
        let plain = store_in(dir.path());
        let mut roots = plain.roots.clone();
        drop(plain);
        if is_root {
            roots.inplace = vec![docs.to_string_lossy().into_owned()];
        }
        let (engine, repo, plan) = setup_by(dir.path(), store_with(dir.path(), roots), restic).await;
        std::fs::create_dir(docs.join("sub")).unwrap();
        std::fs::write(docs.join("sub/b.txt"), "then").unwrap();
        let folders = [docs.parent().unwrap().to_path_buf(), docs.clone(), docs.join("sub")];
        let give = |mode: u32| {
            for folder in &folders {
                std::fs::set_permissions(folder, std::fs::Permissions::from_mode(mode)).unwrap();
            }
        };
        let modes = || [0, 1, 2].map(|at| folders[at].metadata().unwrap().mode() & 0o7777);
        give(0o750);
        assert_eq!(run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await.status(), SUCCESS);
        for (existing, then) in [("rollback", true), ("replace", true), ("keep", false)] {
            give(0o777);
            std::fs::write(docs.join("new"), "since").unwrap();
            let back = json!({"snapshot": "latest", "paths": [docs], "into": "in_place", "existing": existing});
            let told = run(&engine, RESTORE, &repo, None, back).await.with_log();
            assert_eq!(
                (&told["status"], &told["error_code"]),
                (&json!(SUCCESS), &Value::Null),
                "{existing}: {told}"
            );
            let now = if then { 0o750 } else { 0o777 };
            assert_eq!(modes(), [0o777, now, now], "{existing}, {is_root}: {told}");
            assert_eq!(docs.join("new").exists(), existing != "rollback", "{existing}: {told}");
            assert!(
                docs.join("a.txt").is_file() && docs.join("sub/b.txt").is_file(),
                "{existing}: {told}"
            );
        }
    }
}

/// A rollback to a folder that had nothing in it deletes nothing, for restic does not look there then: it is told, in the preview
/// too, and is no success. With nothing there now it is as it was. With the engine that QUICKREST_TEST_ENGINE names, when there
/// is one.
#[tokio::test]
async fn real_engine_goes_back_to_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let restic = real_restic(dir.path()).unwrap_or_else(|| fake_restic(dir.path()).0);
    let (engine, repo, plan) = setup_by(dir.path(), store_in(dir.path()), restic).await;
    let docs = dir.path().join("data/docs");
    let empty = docs.join("empty");
    std::fs::create_dir(&empty).unwrap();
    assert_eq!(run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await.status(), SUCCESS);
    let back = async |paths: &[&std::path::Path]| {
        let back = json!({"snapshot": "latest", "paths": paths, "into": "in_place", "existing": "rollback"});
        run(&engine, RESTORE, &repo, None, back).await.with_log()
    };
    let told = back(&[&empty]).await;
    assert_eq!(told["status"], json!(SUCCESS), "{told}");
    std::fs::write(empty.join("since"), "x").unwrap();
    let ended = (json!(FAILED), json!("restore_rollback_empty"));
    std::fs::create_dir(docs.join("sub")).unwrap();
    let told = back(&[&empty]).await;
    assert_eq!((&told["status"], &told["error_code"]), (&ended.0, &ended.1), "{told}");
    assert!(
        told["error"].as_str().unwrap().ends_with("/docs/empty") && empty.join("since").exists(),
        "{told}"
    );
    // In another folder that is rolled back restic looks at it.
    let told = back(&[&docs]).await;
    assert_eq!(told["status"], json!(SUCCESS), "{told}");
    assert!(
        empty.is_dir() && !empty.join("since").exists() && !docs.join("sub").exists(),
        "{told}"
    );
}

/// A folder that is there and stays as it is need not take what it had in the backup: that restic cannot give it that, on a disk
/// that may only be read for example, is no failure. Of one that has just been made it is, so where all is to be as then, and so
/// whatever else is wrong with a folder.
#[tokio::test]
async fn a_folder_that_stays_need_not_take_what_it_had() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, repo, plan) = setup(dir.path()).await;
    let docs = dir.path().join("data/docs");
    std::fs::create_dir(docs.join("sub")).unwrap();
    std::fs::write(docs.join("sub/b.txt"), "then").unwrap();
    std::fs::create_dir(docs.join("empty")).unwrap();
    assert_eq!(run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await.status(), SUCCESS);
    for (said, failures) in [
        ("lchown {}: read-only file system", &["sub", "replace"][..]),
        // What NFS gives to each folder is no failure of any restore.
        ("xattr.LRemove {} system.nfs4_acl: invalid argument", &[]),
        (
            "{}: the folder is not in the repository",
            &["a.txt", "sub/b.txt", "sub", "replace"],
        ),
    ] {
        std::fs::write(dir.path().join("bare-folders"), said).unwrap();
        for (existing, gone, count) in [
            ("keep", "a.txt", 3),
            ("newer", "sub/b.txt", 3),
            ("keep", "sub", 2),
            ("replace", "a.txt", 0),
        ] {
            let path = docs.join(gone);
            let _ = if path.is_dir() {
                std::fs::remove_dir_all(&path)
            } else {
                std::fs::remove_file(&path)
            };
            let back = json!({"snapshot": "latest", "paths": [docs], "into": "in_place", "existing": existing});
            let told = run(&engine, RESTORE, &repo, None, back).await.with_log();
            let what = format!("{said}, {existing}, {gone}: {told}");
            let fails = failures.contains(&if count > 0 { gone } else { existing });
            let (failed, went_well) = ((json!(FAILED), json!("restore_unwritten")), (json!(SUCCESS), Value::Null));
            let wanted = if fails { &failed } else { &went_well };
            assert_eq!((&told["status"], &told["error_code"]), (&wanted.0, &wanted.1), "{what}");
            assert!(docs.join("a.txt").is_file() && docs.join("sub/b.txt").is_file(), "{what}");
            let words = format!("Left as they were: {count} folders");
            assert_eq!(told["log"].to_string().contains(&words), count > 0 && !fails, "{what}");
            if count == 3 && !fails {
                assert_eq!(told["summary"]["files_restored"], json!(1), "{what}");
            }
        }
        // One alone, with nothing in it to write or to leave: it is there, and that is all that was asked.
        for (existing, failure) in [("keep", "a.txt"), ("replace", "replace")] {
            let back = json!({"snapshot": "latest", "paths": [docs.join("empty")], "into": "in_place", "existing": existing});
            let told = run(&engine, RESTORE, &repo, None, back).await.with_log();
            let wanted = if failures.contains(&failure) { FAILED } else { SUCCESS };
            assert_eq!(told["status"], json!(wanted), "{said}, {existing}: {told}");
        }
    }
}

/// A folder whose name is not UTF-8, as on an old share, stays as it is too: restic does not say which bytes it has. A file that
/// stands in the place of one is told. With the engine that QUICKREST_TEST_ENGINE names, when there is one.
#[tokio::test]
async fn real_engine_leaves_a_folder_of_any_name() {
    use std::os::unix::ffi::OsStrExt as _;
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
    let dir = tempfile::tempdir().unwrap();
    let restic = real_restic(dir.path()).unwrap_or_else(|| fake_restic(dir.path()).0);
    let (engine, repo, plan) = setup_by(dir.path(), store_in(dir.path()), restic).await;
    let docs = dir.path().join("data/docs");
    let odd = docs.join(std::ffi::OsStr::from_bytes(b"caf\xe9"));
    std::fs::create_dir(&odd).unwrap();
    std::fs::write(odd.join("file"), "then").unwrap();
    let mode = |mode: u32| std::fs::set_permissions(&odd, std::fs::Permissions::from_mode(mode)).unwrap();
    mode(0o755);
    assert_eq!(run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await.status(), SUCCESS);
    mode(0o700);
    std::fs::remove_file(odd.join("file")).unwrap();
    let back = json!({"snapshot": "latest", "paths": [docs], "into": "in_place", "existing": "keep"});
    let told = run(&engine, RESTORE, &repo, None, back.clone()).await.with_log();
    assert_eq!(told["status"], json!(SUCCESS), "{told}");
    assert!(odd.join("file").is_file(), "{told}");
    assert_eq!(odd.metadata().unwrap().mode() & 0o777, 0o700, "{told}");
    std::fs::remove_dir_all(&odd).unwrap();
    std::fs::write(&odd, "mine").unwrap();
    let told = run(&engine, RESTORE, &repo, None, back).await.with_log();
    assert_eq!(
        (&told["status"], &told["error_code"]),
        (&json!(FAILED), &json!("in_the_way")),
        "{told}"
    );
    assert_eq!(std::fs::read_to_string(&odd).unwrap(), "mine");
}

/// So many names of files that are kept as they are would each be a pattern for restic: such a restore is refused, and one of
/// fewer is not.
#[tokio::test]
async fn names_of_kept_files_beyond_count() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, repo, plan) = setup(dir.path()).await;
    let docs = dir.path().join("data/docs");
    for n in 0..501 {
        std::fs::hard_link(docs.join("a.txt"), docs.join(format!("b{n:03}"))).unwrap();
    }
    assert_eq!(run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await.status(), SUCCESS);
    std::fs::remove_dir_all(&docs).unwrap();
    std::fs::create_dir(&docs).unwrap();
    std::fs::write(docs.join("a.txt"), "since").unwrap();
    let back = json!({"snapshot": "latest", "paths": [docs], "into": "in_place", "existing": "keep"});
    let told = run(&engine, RESTORE, &repo, None, back.clone()).await.with_log();
    let ended = (&told["status"], &told["error_code"]);
    assert_eq!(ended, (&json!(FAILED), &json!("restore_linked")), "{told}");
    assert!(told["error"].as_str().unwrap().ends_with("/docs/b000"), "{told}");
    assert_eq!(std::fs::read_dir(&docs).unwrap().count(), 1);
    // One of them is there.
    std::fs::write(docs.join("b007"), "since").unwrap();
    let told = run(&engine, RESTORE, &repo, None, back).await.with_log();
    assert_eq!(told["status"], json!(SUCCESS), "{told}");
    let held = ["a.txt", "b000", "b007", "b500"].map(|name| std::fs::read_to_string(docs.join(name)).unwrap());
    assert_eq!(held, ["since", "hello", "since", "hello"]);
}

/// A prune that sees fewer snapshots than there are would delete what the others have: it is stopped before that, and says
/// so. One that sees them all goes on, and so it is with one more, that somebody has just made there.
#[tokio::test]
async fn a_prune_that_does_not_see_every_snapshot_is_stopped() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, repo, plan) = setup(dir.path()).await;
    for _ in 0..2 {
        assert_eq!(run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await.status(), SUCCESS);
    }
    // That of the configuration is one of them.
    for sees in ["0", "2"] {
        std::fs::write(dir.path().join("prune-sees"), sees).unwrap();
        let told = run(&engine, PRUNE, &repo, None, Value::Null).await.with_log();
        let ended = (&told["status"], &told["error_code"]);
        assert_eq!(ended, (&json!(FAILED), &json!("prune_unseen")), "{told}");
        assert_eq!(
            told["error"],
            format!("It saw {sees} of the 3 snapshots that were there a moment before")
        );
        assert!(!told["log"].to_string().contains("removing"), "{told}");
        // One typed in the console too.
        let typed = json!({"args": ["prune", "--max-unused=0"]});
        let told = run(&engine, COMMAND, &repo, Some(&plan), typed).await.with_log();
        assert_eq!((&told["status"], &told["error_code"]), ended, "{told}");
        assert!(!told["log"].to_string().contains("removing"), "{told}");
    }
    std::fs::write(dir.path().join("prune-sees"), "4").unwrap();
    assert_eq!(run(&engine, PRUNE, &repo, None, Value::Null).await.status(), SUCCESS);
    std::fs::remove_file(dir.path().join("prune-sees")).unwrap();
    let told = run(&engine, PRUNE, &repo, None, Value::Null).await.with_log();
    assert_eq!(told["status"], json!(SUCCESS), "{told}");
    assert!(told["log"].to_string().contains("still in use for 3 snapshots"), "{told}");
}

/// Where the storage shows no snapshot a prune would delete all there is: it does not begin, and fails. At its time on a
/// repository that no backup was written to yet there is only nothing to do.
#[tokio::test]
async fn a_prune_without_any_snapshot_does_not_begin() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, repo, plan) = setup(dir.path()).await;
    let prune = async |trigger: &str| {
        let op = engine.submit(PRUNE, &repo, None, trigger, Value::Null).await.unwrap();
        op.finished().await;
        let told = op.with_log();
        assert!(!told["log"].to_string().contains("still in use for"), "{told}");
        (op.status(), op.error_code().unwrap_or_default())
    };
    let refused = (FAILED.to_string(), "prune_no_snapshot".to_string());
    assert_eq!(prune("schedule").await.0, CANCELLED);
    assert_eq!(prune("manual").await, refused);
    assert_eq!(run(&engine, CHECK, &repo, None, Value::Null).await.status(), SUCCESS);
    assert_eq!(run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await.status(), SUCCESS);
    // Its folder of the snapshots cannot be read any more: that is an empty list, without an error.
    let place = std::path::PathBuf::from(engine.store.config().repo(&repo).unwrap().url.clone()).join("repo.json");
    let mut data: Value = serde_json::from_slice(&std::fs::read(&place).unwrap()).unwrap();
    data["snapshots"] = json!([]);
    std::fs::write(&place, data.to_string()).unwrap();
    assert_eq!(prune("schedule").await, refused);
    // restic's check finds no error there, and nothing can be restored.
    let check = run(&engine, CHECK, &repo, None, Value::Null).await;
    let ended = (check.status(), check.error_code().unwrap_or_default());
    assert_eq!(ended, (FAILED.into(), "check_no_snapshot".into()), "{:?}", check.with_log());
    let doubts = crate::dashboard::doubts_told(&engine.store.config(), &engine.history, &plan).unwrap();
    assert_eq!(doubts[0]["damaged"], json!(true), "{doubts}");
    let typed = run(&engine, COMMAND, &repo, Some(&plan), json!({"args": ["prune"]})).await;
    assert_eq!((typed.status(), typed.error_code().unwrap_or_default()), refused);
}

/// A storage may show a new file only after a while, and a prune deletes the data of a snapshot that it does not see: it waits
/// for the last one that was put there, and does not begin without. One that was deleted here is not waited for, by whatever
/// way it went. One that is gone without that is told by a check too; the next backup puts another one there.
#[tokio::test]
async fn a_prune_waits_for_the_last_snapshot_to_be_shown() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, repo, plan) = setup(dir.path()).await;
    let unshown = |looks: usize| std::fs::write(dir.path().join("unshown"), looks.to_string()).unwrap();
    let place = PathBuf::from(&engine.store.config().repo(&repo).unwrap().url).join("repo.json");
    let read = || -> Value { serde_json::from_slice(&std::fs::read(&place).unwrap()).unwrap() };
    let ids = || -> Vec<String> {
        let all = read()["snapshots"].as_array().unwrap().clone();
        all.iter().map(|one| one["id"].as_str().unwrap().to_string()).collect()
    };
    let made = async |kind: &str, given: Value| {
        let of = [BACKUP, COMMAND].contains(&kind).then_some(plan.as_str());
        let told = run(&engine, kind, &repo, of, given).await.with_log();
        let code = told["error_code"].as_str().unwrap_or_default().to_string();
        (told["status"].as_str().unwrap().to_string(), code, told.to_string())
    };
    let well = async |kind: &str, given: Value| {
        let (status, code, told) = made(kind, given).await;
        assert_eq!((status.as_str(), code.as_str()), (SUCCESS, ""), "{told}");
        told
    };
    let (waits, now, begins) = (
        "does not show the snapshot of",
        "Its list is as it should be now",
        "still in use for",
    );
    let typed = json!({"args": ["prune"]});
    // The last one is that of the configuration, and then that of the plan.
    for _ in 0..2 {
        well(BACKUP, Value::Null).await;
        unshown(3);
        let told = well(PRUNE, Value::Null).await;
        assert!([waits, now, begins].iter().all(|words| told.contains(words)), "{told}");
        for (kind, given) in [(PRUNE, Value::Null), (COMMAND, typed.clone())] {
            unshown(99);
            let (status, code, told) = made(kind, given).await;
            assert_eq!((status.as_str(), code.as_str()), (FAILED, "prune_unseen"), "{told}");
            assert!(told.contains(waits) && !told.contains(begins), "{told}");
        }
        unshown(0);
    }
    // Of very many the last ones are asked for.
    std::fs::write(dir.path().join("very-many"), "").unwrap();
    for (kind, looks, ended) in [(PRUNE, 0, SUCCESS), (CHECK, 2, SUCCESS), (PRUNE, 99, FAILED)] {
        unshown(looks);
        let (status, _, told) = made(kind, Value::Null).await;
        assert_eq!((status.as_str(), told.contains(waits)), (ended, looks > 0), "{told}");
    }
    unshown(0);
    std::fs::remove_file(dir.path().join("very-many")).unwrap();
    // Another one is deleted, and the last one is still waited for.
    well(BACKUP, Value::Null).await;
    let old = ids().into_iter().nth(1).unwrap();
    well(FORGET, json!({"snapshots": [old]})).await;
    unshown(2);
    assert!(well(PRUNE, Value::Null).await.contains(now));
    for way in ["console", "page", "delayed"] {
        well(BACKUP, Value::Null).await;
        let last = ids().pop().unwrap();
        let (kind, given) = match way {
            "console" => (COMMAND, json!({"args": ["forget", last]})),
            "page" => (FORGET, json!({"snapshots": [last]})),
            _ => {
                engine.force_delete_delay(1);
                engine
                    .deletions
                    .ask(&repo, std::slice::from_ref(&last), "ann", 0, 0)
                    .await
                    .unwrap();
                (FORGET, json!({"snapshots": [last], "delayed": true}))
            }
        };
        well(kind, given).await;
        assert!(!ids().contains(&last), "{way}");
        let told = well(PRUNE, Value::Null).await;
        assert!(!told.contains(waits) && told.contains(begins), "{way}: {told}");
    }
    // Somebody else took it away.
    well(BACKUP, Value::Null).await;
    let mut data = read();
    data["snapshots"].as_array_mut().unwrap().pop();
    std::fs::write(&place, data.to_string()).unwrap();
    assert_eq!(made(PRUNE, Value::Null).await.1, "prune_unseen");
    let (status, code, told) = made(CHECK, Value::Null).await;
    assert_eq!((status.as_str(), code.as_str()), (WARNING, "check_unseen"), "{told}");
    well(BACKUP, Value::Null).await;
    for kind in [PRUNE, CHECK] {
        assert!(!well(kind, Value::Null).await.contains(waits));
    }
}

/// A retention may take the last one away that was put there, when those of before have a later date: the clock was some
/// minutes ahead. With deletions that wait too. Nothing is left to wait for then.
#[tokio::test]
async fn a_prune_does_not_wait_for_what_the_retention_took() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, repo, plan) = setup(dir.path()).await;
    let target = engine.store.target(engine.store.config().repo(&repo).unwrap(), None).unwrap();
    let data = dir.path().join("data").to_string_lossy().into_owned();
    let soon = crate::clock::utc_text("%Y-%m-%d %H:%M:%S", 300);
    for _ in 0..2 {
        let args = [
            "backup",
            &format!("--time={soon}"),
            &format!("--tag=qr-plan-{plan}"),
            "--",
            &data,
        ]
        .map(str::to_string);
        let never = CancellationToken::new();
        let done = engine.restic.run(&target, &args, None, None, None, false, &never).await;
        assert_eq!(done.unwrap().exit_code, 0);
    }
    for delayed in [false, true] {
        let wait = async |hours: i32| engine.store.save_settings(&json!({"delete_delay": hours})).await.unwrap();
        wait(i32::from(delayed)).await;
        let made = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await;
        assert_eq!(
            made.row().summary.unwrap()["forgot"],
            json!(i32::from(!delayed)),
            "{:?}",
            made.with_log()
        );
        if delayed {
            // It waits since two hours ago.
            let last = made.row().summary.unwrap()["snapshot_id"].as_str().unwrap().to_string();
            engine.deletions.done(&repo, std::slice::from_ref(&last)).await.unwrap();
            let then = now_seconds() - 7200;
            engine
                .deletions
                .retention(&repo, &plan, &[(last, None)], then, 1)
                .await
                .unwrap();
            let asked = run(&engine, FORGET, &repo, Some(&plan), Value::Null).await;
            assert_eq!(asked.row().summary.unwrap()["forgot"], json!(1), "{:?}", asked.with_log());
        }
        let told = run(&engine, PRUNE, &repo, None, Value::Null).await.with_log();
        assert_eq!(told["status"], json!(SUCCESS), "{told}");
        assert!(!told["log"].to_string().contains("does not show"), "{told}");
    }
}

/// A copy waits for the snapshot that was just made, in the storage that it copies from: without it that copy was not made,
/// and is told so. What was copied last is waited for by a prune of the copy.
#[tokio::test]
async fn a_copy_waits_for_what_was_just_made() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, repos, _) = plan_with_a_copy(dir.path()).await;
    let config = engine.store.config();
    let place = |repo: &str| config.repo(repo).unwrap().url.clone();
    let unshown = |looks: usize, repo: &str| {
        std::fs::write(dir.path().join("unshown"), format!("{looks} {}", place(repo))).unwrap();
    };
    let held = |repo: &str| {
        let told = std::fs::read_to_string(PathBuf::from(place(repo)).join("repo.json")).unwrap();
        let told: Value = serde_json::from_str(&told).unwrap();
        let all = told["snapshots"].as_array().unwrap().clone();
        all.into_iter()
            .filter(|one| !one["tags"].to_string().contains(CONFIG_TAG))
            .count()
    };
    let backup = async || run(&engine, BACKUP, &repos[0], Some(&repos[0]), Value::Null).await.with_log();
    // The retention and the configuration look too.
    unshown(5, &repos[0]);
    let told = backup().await;
    assert_eq!(told["status"], json!(SUCCESS), "{told}");
    assert_eq!((held(&repos[0]), held(&repos[1])), (2, 2), "{told}");
    unshown(99, &repos[0]);
    let told = backup().await;
    assert_eq!(
        (&told["status"], &told["error_code"]),
        (&json!(WARNING), &json!("replica_failed")),
        "{told}"
    );
    assert_eq!(
        told["summary"]["replicas"],
        json!([{"repo": repos[1], "ok": false, "code": "copy_unseen"}])
    );
    assert_eq!((held(&repos[0]), held(&repos[1])), (3, 2), "{told}");
    // What the copy has is not waited for in vain.
    unshown(0, &repos[0]);
    let prune = async || run(&engine, PRUNE, &repos[1], None, Value::Null).await.with_log();
    assert!(!prune().await.to_string().contains("does not show"));
    assert_eq!(backup().await["status"], json!(SUCCESS));
    assert_eq!((held(&repos[0]), held(&repos[1])), (4, 4));
    unshown(99, &repos[1]);
    let told = prune().await;
    assert_eq!(told["error_code"], json!("prune_unseen"), "{told}");
}

/// A storage may list a snapshot for a while after it was deleted, and restic, which finds nothing where it is, works with none
/// then. So it was for the copy right after a retention, which names now those that it takes. A prune and a check, which look
/// at every one, wait for that to be over.
#[tokio::test]
async fn a_deleted_snapshot_may_be_listed_for_a_while() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, repos, _) = plan_with_a_copy(dir.path()).await;
    let mut document = serde_json::to_value(engine.store.config().plan(&repos[0]).unwrap()).unwrap();
    document["retention"] = json!({"keep_last": 1, "keep_daily": 0, "keep_weekly": 0, "keep_monthly": 0});
    document["retries"] = json!(0);
    engine.store.save_plan(Some(&repos[0]), &document).await.unwrap();
    std::fs::write(dir.path().join("ghosts"), "99").unwrap();
    let told = run(&engine, BACKUP, &repos[0], Some(&repos[0]), Value::Null).await.with_log();
    assert_eq!(
        (&told["status"], &told["summary"]["replicas"][0]["ok"]),
        (&json!(SUCCESS), &json!(true)),
        "{told}"
    );
    let waits = "The storage still lists a snapshot that was deleted: looking again";
    assert!(!told["log"].to_string().contains(waits), "{told}");
    let gone = PathBuf::from(&engine.store.config().repo(&repos[0]).unwrap().url).join("gone");
    for (kind, looks, wanted) in [(PRUNE, None, FAILED), (PRUNE, Some(4), SUCCESS), (CHECK, Some(4), SUCCESS)] {
        if let Some(looks) = looks {
            std::fs::write(&gone, format!("{} {looks}", "a".repeat(64))).unwrap();
        }
        let told = run(&engine, kind, &repos[0], None, Value::Null).await.with_log();
        assert_eq!(told["status"], json!(wanted), "{told}");
        assert!(told["log"].to_string().contains(waits), "{told}");
    }
    // So may a file of the index, which a prune writes anew: all that reads it goes again. And so does a copy to a
    // repository that lists a snapshot still.
    let _ = std::fs::remove_file(&gone);
    std::fs::remove_file(dir.path().join("ghosts")).unwrap();
    let there = PathBuf::from(&engine.store.config().repo(&repos[1]).unwrap().url).join("gone");
    std::fs::write(there, format!("{} 3", "b".repeat(64))).unwrap();
    let index = PathBuf::from(&engine.store.config().repo(&repos[0]).unwrap().url).join("ghost-index");
    let waits = "The storage still lists a file that was deleted: trying again";
    for (kind, looks, wanted) in [
        (BACKUP, 3, Value::Null),
        (PRUNE, 3, Value::Null),
        (CHECK, 3, Value::Null),
        (VERIFY, 3, Value::Null),
        (BACKUP, 99, json!("index_gone")),
        (CHECK, 99, json!("repo_damaged")),
    ] {
        std::fs::write(&index, looks.to_string()).unwrap();
        let of = (kind == BACKUP).then_some(repos[0].as_str());
        let op = run(&engine, kind, &repos[0], of, Value::Null).await;
        let told = op.with_log();
        assert_eq!(told["error_code"], wanted, "{told}");
        // In the extended log it is for each of them, in the other one where restic's own words are.
        let steps = steps::tests::told(&engine.steps, op.id);
        assert!(
            looks > 3 || steps.iter().any(|(_, _, words)| words.contains(waits)),
            "{steps:?}"
        );
        assert_eq!(told["log"].to_string().contains(waits), kind != VERIFY, "{told}");
    }
}

/// One snapshot whose file is damaged, some hundred bytes, and restic lists none of the others, and begins no backup. The
/// backups go on, each with a warning, and the copies too; the others can be listed, restored, tested, pinned and deleted.
/// What removes by what it sees does not begin. Once that one is taken away by its name all is well. With the engine that
/// QUICKREST_TEST_ENGINE names, when there is one.
#[tokio::test]
async fn real_engine_goes_on_beside_a_damaged_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let real = real_restic(dir.path());
    let is_real = real.is_some();
    let restic = real.unwrap_or_else(|| fake_restic(dir.path()).0);
    let (engine, repos, back) = plan_with_a_copy_by(dir.path(), restic).await;
    let docs = dir.path().join("data/docs");
    let keep = async |for_ever: bool| {
        let mut document = serde_json::to_value(engine.store.config().plan(&repos[0]).unwrap()).unwrap();
        document["retention"] = json!({"keep_last": 9, "keep_daily": 0, "keep_weekly": 0, "keep_monthly": 0});
        document["forget"] = json!(!for_ever);
        engine.store.save_plan(Some(&repos[0]), &document).await.unwrap();
    };
    keep(true).await;
    let made = async |kind: &str, repo: &str, given: Value| {
        let of = [BACKUP, COMMAND].contains(&kind).then_some(repos[0].as_str());
        let told = run(&engine, kind, repo, of, given).await.with_log();
        let code = told["error_code"].as_str().unwrap_or_default().to_string();
        (told["status"].as_str().unwrap().to_string(), code, told)
    };
    let backup = async |name: &str| {
        std::fs::write(docs.join(name), name).unwrap();
        made(BACKUP, &repos[0], Value::Null).await
    };
    let id_of = |told: &Value| told["summary"]["snapshot_id"].as_str().unwrap().to_string();
    let second = id_of(&backup("b.txt").await.2);
    let damaged = back["snapshot"].as_str().unwrap().to_string();
    let place = PathBuf::from(&engine.store.config().repo(&repos[0]).unwrap().url);
    if is_real {
        let file = place.join("snapshots").join(&damaged);
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
        // As after a power cut on a disk that had not written it.
        std::fs::write(&file, "").unwrap();
        std::fs::remove_dir_all(dir.path().join("cache")).unwrap();
    } else {
        std::fs::write(place.join("damaged"), &damaged).unwrap();
    }
    let (status, code, told) = backup("c.txt").await;
    assert_eq!((status.as_str(), code.as_str()), (WARNING, "snapshot_damaged"), "{told}");
    assert!(told["error"].as_str().unwrap().contains(&damaged[..8]), "{told}");
    let begun = format!("Begun again, compared with the snapshot {}", &second[..8]);
    assert!(told["log"].to_string().contains(&begun), "{told}");
    assert_eq!(told["summary"]["replicas"][0]["ok"], json!(true), "{told}");
    let third = id_of(&told);
    let target = |repo: &str| engine.store.target(engine.store.config().repo(repo).unwrap(), None).unwrap();
    let never = CancellationToken::new();
    for (repo, missing, tag) in [
        (
            &repos[0],
            vec![damaged[..8].to_string()],
            format!("--tag=qr-plan-{}", repos[0]),
        ),
        (&repos[1], vec![], format!("--tag=qr-plan-{}", repos[0])),
    ] {
        let listed = engine
            .restic
            .snapshots(&target(repo), &["--no-lock", &tag], &never)
            .await
            .unwrap();
        assert_eq!(
            (listed.all.len(), &listed.damaged),
            (3 - missing.len(), &missing),
            "{listed:?}"
        );
    }
    // What is asked of one of the others, by its name.
    std::fs::remove_file(docs.join("b.txt")).unwrap();
    let restore = json!({"snapshot": second, "paths": [docs], "into": "in_place", "existing": "keep"});
    for (kind, given) in [
        (VERIFY, Value::Null),
        (RESTORE, restore),
        (PIN, json!({"snapshot": third, "pinned": true})),
        (FORGET, json!({"snapshots": [second]})),
    ] {
        let (status, _, told) = made(kind, &repos[0], given).await;
        assert_eq!(status, SUCCESS, "{told}");
    }
    assert_eq!(std::fs::read_to_string(docs.join("b.txt")).unwrap(), "b.txt");
    for (kind, wanted) in [(PRUNE, "snapshot_damaged"), (CHECK, "repo_damaged")] {
        let (status, code, told) = made(kind, &repos[0], Value::Null).await;
        assert_eq!((status.as_str(), code.as_str()), (FAILED, wanted), "{told}");
    }
    keep(false).await;
    if !is_real {
        // The retention waits, and the backup is a backup. With all of them damaged it is not that there is none.
        let (status, code, told) = backup("e.txt").await;
        assert_eq!((status.as_str(), code.as_str()), (WARNING, "snapshot_damaged"), "{told}");
        assert!(
            told["log"]
                .to_string()
                .contains("Retention not applied: failed to load snapshot"),
            "{told}"
        );
        let data: Value = serde_json::from_slice(&std::fs::read(place.join("repo.json")).unwrap()).unwrap();
        let all = data["snapshots"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|one| one["id"].as_str());
        std::fs::write(place.join("damaged"), all.collect::<Vec<_>>().join(" ")).unwrap();
        let (_, code, told) = made(PRUNE, &repos[0], Value::Null).await;
        assert_eq!(code, "snapshot_damaged", "{told}");
        // The one that was just made, as by a power cut at the end of it: the copy is without it, and is told so at once.
        std::fs::write(dir.path().join("damages"), "").unwrap();
        let (status, _, told) = backup("f.txt").await;
        assert_eq!(status, WARNING, "{told}");
        assert_eq!(told["summary"]["replicas"][0]["code"], json!("snapshot_damaged"), "{told}");
        assert!(!told["log"].to_string().contains("looking again"), "{told}");
        std::fs::remove_file(dir.path().join("damages")).unwrap();
        std::fs::write(place.join("damaged"), &damaged).unwrap();
    }
    let repair = json!({"args": ["repair", "snapshots", "--forget", &damaged[..8]]});
    assert_eq!(made(COMMAND, &repos[0], repair).await.0, SUCCESS);
    assert_eq!(backup("d.txt").await.0, SUCCESS);
    for kind in [PRUNE, CHECK] {
        let (status, _, told) = made(kind, &repos[0], Value::Null).await;
        assert_eq!(status, SUCCESS, "{told}");
    }
}

/// The true engine says how many snapshots its prune goes by, in the words that are listened for.
#[tokio::test]
async fn real_engine_says_what_its_prune_goes_by() {
    let dir = tempfile::tempdir().unwrap();
    let Some(restic) = real_restic(dir.path()) else { return };
    let (engine, repo, plan) = setup_by(dir.path(), store_in(dir.path()), restic).await;
    for _ in 0..2 {
        assert_eq!(run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await.status(), SUCCESS);
    }
    let told = run(&engine, PRUNE, &repo, None, Value::Null).await.with_log();
    assert_eq!(told["status"], json!(SUCCESS), "{told}");
    let lines = told["log"].as_array().unwrap().iter().filter_map(Value::as_str);
    let place = std::path::PathBuf::from(engine.store.config().repo(&repo).unwrap().url.clone());
    let there = std::fs::read_dir(place.join("snapshots")).unwrap().count();
    assert_eq!(lines.filter_map(pruning::goes_by).collect::<Vec<_>>(), [there], "{told}");
}

/// The extended log of an operation has what each of its steps did, and the log of it has none of that: the programs that were
/// started, each new try of the plan, each new try of rclone and, where the plan asks for them, its requests. So has a check of
/// the repository of that plan, which is no operation of a plan.
#[tokio::test]
async fn the_extended_log_has_each_step() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, repo, plan) = setup(dir.path()).await;
    let says = |command: &str, words: &str| std::fs::write(dir.path().join(format!("says-{command}")), words).unwrap();
    let of_rclone = |words: &str| format!("rclone: 2027/01/01 18:33:47 DEBUG : {words}");
    let (tried, request) = ("pacer: low level retry 1/10 (error 429)", "data/1a/1ab2: size = 5 OK");
    let given = "Setting --log-level \"DEBUG\" from environment variable RCLONE_LOG_LEVEL=\"DEBUG\"";
    let all = [tried, request, given].map(of_rclone).join("\n");
    says("backup", &format!("{all}\nFatal: it is far away"));
    says("check", &all);
    for detailed in [false, true] {
        let mut document = serde_json::to_value(engine.store.config().plan(&plan).unwrap()).unwrap();
        document["retries"] = json!(1);
        document["retry_delay"] = json!(1);
        document["log_requests"] = json!(detailed);
        engine.store.save_plan(Some(&plan), &document).await.unwrap();
        let backup = engine
            .submit(BACKUP, &repo, Some(&plan), "manual", Value::Null)
            .await
            .unwrap();
        while !lock(&backup.state).progress.contains_key("retry_at") {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        // The minute until its next try is over at once.
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(61)).await;
        tokio::time::resume();
        backup.finished().await;
        let check = run(&engine, CHECK, &repo, None, Value::Null).await;
        assert_eq!((backup.status(), check.status()), (FAILED.into(), FAILED.into()));
        for (op, tries) in [(&backup, 2), (&check, 1)] {
            let told = steps::tests::told(&engine.steps, op.id);
            let count = |source: &str, level: &str, words: &str| {
                let is_it = |one: &&(String, &str, String)| one.0 == source && one.1 == level && one.2.starts_with(words);
                told.iter().filter(is_it).count()
            };
            let command = format!("restic {}", op.kind);
            assert_eq!(count(SOURCE_RESTIC, "step", &format!("Start: {command} ")), tries, "{told:?}");
            let ended = format!("End: {command} ended with code 1, after ");
            assert_eq!(count(SOURCE_RESTIC, "warning", &ended), tries, "{told:?}");
            assert_eq!(count(SOURCE_RCLONE, "warning", tried), tries, "{told:?}");
            assert_eq!(
                count(SOURCE_RCLONE, "detail", request),
                if detailed { tries } else { 0 },
                "{told:?}"
            );
            assert_eq!(count(SOURCE_RCLONE, "detail", "Setting"), 0, "{told:?}");
            assert_eq!(count(SOURCE_QUICKREST, "warning", "Attempt 2 of 2"), tries - 1, "{told:?}");
            let (first, last) = (&told[0].2, told.last().unwrap());
            let kind = if op.kind == BACKUP { "Backup" } else { "Check" };
            assert!(first.starts_with(&format!("{kind} #{} of ", op.id)) && first.contains(", on disk. Started by: "));
            assert!(
                last.1 == "error" && last.2.starts_with("Failed (QR-4013), after "),
                "{last:?}"
            );
            let log = op.with_log()["log"].to_string();
            assert!(log.contains("\"Failed (QR-4013): "), "{log}");
            let nothing = ["low level retry", "size = 5", "Start: ", "Attempt"];
            assert!(nothing.iter().all(|words| !log.contains(words)), "{log}");
        }
    }
    // What waits for its turn says so, once.
    for command in ["backup", "check"] {
        std::fs::remove_file(dir.path().join(format!("says-{command}"))).unwrap();
    }
    let (size, places) = lock(&engine.slots).clone();
    let all = places.acquire_many_owned(u32::try_from(size).unwrap()).await.unwrap();
    let op = engine
        .submit(BACKUP, &repo, Some(&plan), "manual", Value::Null)
        .await
        .unwrap();
    let waits = || {
        let told = steps::tests::told(&engine.steps, op.id);
        told.iter().filter(|one| one.2.starts_with("Waiting for its turn")).count()
    };
    let began = std::time::Instant::now();
    while waits() == 0 {
        assert!(began.elapsed() < Duration::from_secs(20));
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    drop(all);
    op.finished().await;
    assert_eq!((op.status().as_str(), waits()), (SUCCESS, 1));
}

/// Two folders of a repository with one name, as a Google Drive allows, are put together before what uses it: rclone finds by
/// its path what is in one of them alone. What goes wrong with it is in the log, and stops nothing. On another cloud, and
/// before what does not need all of it, nobody looks.
#[tokio::test]
async fn folders_that_are_there_twice_are_put_together() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, _, _) = setup(dir.path()).await;
    let cloud = dir.path().join("cloud");
    std::fs::create_dir(&cloud).unwrap();
    let rclone = Arc::new(fake_rclone_reading(dir.path(), &cloud));
    engine.set_sources(rclone, dir.path().join("staging"));
    let beside = |end: &str| dir.path().join(format!("cloud.{end}"));
    let joined = || std::fs::read_to_string(beside("joined")).unwrap_or_default();
    // A check asks for the snapshots first.
    std::fs::write(dir.path().join("says-snapshots"), "Fatal: it is far away").unwrap();
    for (of, twins, log) in [
        ("drive", "data/4f data/a0", "for each of these: data/4f, data/a0"),
        ("drive", "", ""),
        ("mega", "data/4f", "for each of these: data/4f"),
        ("b2", "data/4f", ""),
    ] {
        let storage = json!({"name": format!("{of} {}", twins.len()), "kind": "rclone", "rclone_type": of});
        let storage = engine.store.save_storage(None, &storage).await.unwrap().id;
        let plan = plan_on(&engine.store, dir.path(), &storage, &format!("box/{of}"), json!({}))
            .await
            .id;
        // A prune may do without where each look is one more sign-in.
        for kind in [UNLOCK, PRUNE, CHECK] {
            let _ = std::fs::write(beside("twins"), twins);
            let _ = std::fs::remove_file(beside("joined"));
            let told = run(&engine, kind, &plan, None, Value::Null).await.with_log();
            let looked = kind == CHECK || (kind == PRUNE && of == "drive");
            let wanted = if looked { log } else { "" };
            let said = told["log"].to_string();
            assert_eq!(said.contains("two folders with the same name"), !wanted.is_empty(), "{told}");
            assert!(said.contains(wanted), "{told}");
            let by_folder = if of == "drive" { "ListR" } else { "" };
            let asked = format!("dedupe --dedupe-mode=skip -- {storage}:box/{of} {by_folder}\n");
            assert_eq!(joined(), if wanted.is_empty() { String::new() } else { asked }, "{told}");
        }
    }
    // So they are where no plan has the repository yet.
    let drive = engine
        .store
        .config()
        .storages
        .iter()
        .find(|one| one.rclone_type == "drive")
        .unwrap()
        .id
        .clone();
    let never = CancellationToken::new();
    for twins in ["data/4f", ""] {
        std::fs::write(beside("twins"), twins).unwrap();
        let _ = std::fs::remove_file(beside("joined"));
        assert_eq!(engine.join_twins_in(&drive, "box/other", &never).await, !twins.is_empty());
        assert_eq!(joined().contains(&format!("{drive}:box/other")), !twins.is_empty());
    }
    // Where nothing is deleted from here nothing is moved.
    let storage = json!({"name": "kept", "kind": "rclone", "rclone_type": "drive", "append_only": true});
    let storage = engine.store.save_storage(None, &storage).await.unwrap().id;
    let kept = plan_on(&engine.store, dir.path(), &storage, "box/kept", json!({})).await.id;
    std::fs::write(beside("twins"), "data/4f").unwrap();
    let _ = std::fs::remove_file(beside("joined"));
    let told = run(&engine, CHECK, &kept, None, Value::Null).await.with_log();
    assert!(
        !told["log"].to_string().contains("two folders") && joined().is_empty(),
        "{told}"
    );
    // They could not be: the check is made all the same.
    let drive = engine
        .store
        .config()
        .plans
        .iter()
        .find(|plan| plan.path == "box/drive")
        .unwrap()
        .id
        .clone();
    std::fs::write(beside("twins"), "data/4f").unwrap();
    std::fs::write(beside("apart"), "ERROR : merge duplicate dirs: rate limit").unwrap();
    let told = run(&engine, CHECK, &drive, None, Value::Null).await.with_log();
    assert!(told["log"].to_string().contains("They could not be put together: "), "{told}");
    assert!(told["error"].as_str().unwrap().contains("it is far away"), "{told}");
}

/// A check that the storage did not let look at all there is says so, and what it was refused, and that nothing is to be
/// repaired: no plan has errors for it. So of a restore test. One that finds damage says that; of a repository that is not
/// there any more at its end, that it is gone.
#[tokio::test]
async fn a_storage_that_does_not_answer_is_no_damage() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, repo, plan) = setup(dir.path()).await;
    assert_eq!(run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await.status(), SUCCESS);
    let says = |file: &str, words: &str| std::fs::write(dir.path().join(file), words).unwrap();
    let damaged = || {
        let told = crate::dashboard::doubts_told(&engine.store.config(), &engine.history, &plan).unwrap();
        let told = told.as_array().unwrap().iter();
        told.map(|look| look["damaged"] == true).collect::<Vec<_>>()
    };
    let pack = format!("pack {}: does not exist", "8ee92878".repeat(8));
    let refused = "List(data) failed: unexpected HTTP response (502): 502 Bad Gateway";
    let end = "\nrestic repair packs 8ee92878\n\nFatal: repository contains errors";
    says("says-check", &format!("{refused}\n{pack}\n{end}"));
    let told = run(&engine, CHECK, &repo, None, Value::Null).await.with_log();
    let ended = (&told["status"], &told["error_code"], &told["error"]);
    assert_eq!(ended, (&json!(FAILED), &json!("check_incomplete"), &json!(refused)), "{told}");
    assert!(told["log"].to_string().contains("did not give: do not repair it"), "{told}");
    assert_eq!(damaged(), [false]);
    says("says-check", &format!("{pack}\n{end}"));
    let told = run(&engine, CHECK, &repo, None, Value::Null).await.with_log();
    assert_eq!(
        (&told["status"], &told["error_code"]),
        (&json!(FAILED), &json!("repo_damaged")),
        "{told}"
    );
    assert!(!told["log"].to_string().contains("do not repair it"), "{told}");
    assert_eq!(damaged(), [true]);
    // A restore test, that lists the files and then reads the one that there is.
    let asked = "Load(<data/8ee9287842>, 99, 0) failed: unexpected HTTP response (502): 502 Bad Gateway";
    for command in ["ls", "dump"] {
        for (words, code, damage) in [
            (asked, "restic_failed", [true, false]),
            ("Fatal: ciphertext verification failed", "restore_test_failed", [true, true]),
        ] {
            says(&format!("says-{command}"), words);
            let test = run(&engine, VERIFY, &repo, None, Value::Null).await;
            let ended = (test.status(), test.error_code());
            assert_eq!(ended, (FAILED.into(), Some(code.into())), "{command}: {:?}", test.with_log());
            assert_eq!(damaged(), damage, "{command}: {words}");
        }
        std::fs::remove_file(dir.path().join(format!("says-{command}"))).unwrap();
    }
    // All of it is gone, as a check would say too.
    let place = std::path::PathBuf::from(engine.store.config().repo(&repo).unwrap().url.clone());
    std::fs::remove_file(place.join("repo.json")).unwrap();
    let told = run(&engine, CHECK, &repo, None, Value::Null).await.with_log();
    assert_eq!(
        (&told["status"], &told["error_code"]),
        (&json!(FAILED), &json!("repo_missing")),
        "{told}"
    );
}

/// The same with the engine that QUICKREST_TEST_ENGINE names, and a repository whose files are refused, or damaged for good.
/// Who may read every file is refused none: not for root.
#[tokio::test]
async fn real_engine_tells_damage_from_what_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let Some(restic) = real_restic(dir.path()).filter(|_| !nix::unistd::geteuid().is_root()) else {
        return;
    };
    let (engine, repo, plan) = setup_by(dir.path(), store_in(dir.path()), restic).await;
    let mut document = serde_json::to_value(engine.store.config().plan(&plan).unwrap()).unwrap();
    document["check_subset"] = json!("100%");
    engine.store.save_plan(Some(&plan), &document).await.unwrap();
    assert_eq!(run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await.status(), SUCCESS);
    let data = std::path::PathBuf::from(engine.store.config().repo(&repo).unwrap().url.clone()).join("data");
    let mode = |path: &std::path::Path, mode: u32| {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    };
    let packs = || {
        let folders = std::fs::read_dir(&data).unwrap().map(|folder| folder.unwrap().path());
        let files = folders.flat_map(|folder| std::fs::read_dir(folder).unwrap().map(|file| file.unwrap().path()));
        files.collect::<Vec<_>>()
    };
    let packs = packs();
    let ends = async |kind: &str| {
        let op = run(&engine, kind, &repo, None, Value::Null).await;
        (op.error_code().unwrap_or_default(), op.with_log())
    };
    assert_eq!(ends(CHECK).await.0, "");
    // The list of the packs, and then each of them.
    mode(&data, 0o300);
    let (code, told) = ends(CHECK).await;
    assert_eq!(code, "check_incomplete", "{told}");
    assert!(told["error"].as_str().unwrap().starts_with("List(data) failed: "), "{told}");
    mode(&data, 0o700);
    for pack in &packs {
        mode(pack, 0o000);
    }
    let (code, told) = ends(CHECK).await;
    assert_eq!(code, "check_incomplete", "{told}");
    let (code, told) = ends(VERIFY).await;
    assert_eq!(code, "restic_failed", "{told}");
    for pack in &packs {
        mode(pack, 0o600);
    }
    assert_eq!(ends(CHECK).await.0, "");
    // One that is gone, also when nobody lists them, and one with other bytes.
    let (pack, away) = (&packs[0], dir.path().join("away"));
    std::fs::rename(pack, &away).unwrap();
    for refused in [false, true] {
        mode(&data, if refused { 0o300 } else { 0o700 });
        let (code, told) = ends(CHECK).await;
        assert_eq!(code, "repo_damaged", "{told}");
    }
    mode(&data, 0o700);
    std::fs::rename(&away, pack).unwrap();
    for pack in &packs {
        let mut bytes = std::fs::read(pack).unwrap();
        bytes[0] ^= 255;
        std::fs::write(pack, bytes).unwrap();
    }
    let (code, told) = ends(CHECK).await;
    assert_eq!(code, "repo_damaged", "{told}");
    let (code, told) = ends(VERIFY).await;
    assert_eq!(code, "restore_test_failed", "{told}");
}

/// The backup made before a restore in place does not take away the snapshot that is restored, the oldest
/// that the retention keeps: the retention is left to the backup after it.
#[tokio::test]
async fn the_backup_before_a_restore_leaves_its_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, repo, plan) = setup(dir.path()).await;
    let docs = dir.path().join("data/docs");
    let target = engine.store.target(engine.store.config().repo(&repo).unwrap(), None).unwrap();
    let tag = format!("--tag=qr-plan-{plan}");
    let ids = async || {
        let listed = engine
            .restic
            .json(&target, &["snapshots", &tag], &CancellationToken::new())
            .await
            .unwrap();
        let ids = listed
            .as_array()
            .unwrap()
            .iter()
            .map(|one| one["id"].as_str().unwrap().to_string());
        ids.collect::<Vec<_>>()
    };
    for words in ["hello", "since then"] {
        std::fs::write(docs.join("a.txt"), words).unwrap();
        assert_eq!(run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await.status(), SUCCESS);
    }
    let oldest = ids().await[0].clone();
    let back = json!({"snapshot": oldest, "paths": [docs], "into": "in_place", "existing": "rollback", "backup_first": true});
    let op = run(&engine, RESTORE, &repo, None, back).await;
    assert_eq!(op.status(), SUCCESS, "{:?}", op.with_log());
    assert_eq!(std::fs::read_to_string(docs.join("a.txt")).unwrap(), "hello");
    let there = ids().await;
    assert_eq!((there.len(), &there[0]), (3, &oldest));
    let first = engine.history.get(op.id + 1).unwrap().unwrap();
    assert!(
        first
            .log
            .unwrap()
            .iter()
            .any(|line| line.contains("Its retention and its copies are left to the next backup: a restore waits"))
    );
    assert_eq!(run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await.status(), SUCCESS);
    let there = ids().await;
    assert_eq!((there.len(), there.contains(&oldest)), (2, false));
}

/// A restore over the files is undone from the backup made before it, for a week: the backups that come meanwhile do not take
/// that one away, here or in a copy, whatever the counts of the retention say and also when deletions wait.
#[tokio::test]
async fn a_restore_can_be_undone_for_a_week() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, repo, plan) = setup(dir.path()).await;
    let far = local_storage(&engine.store, dir.path(), "far").await;
    let mut document = serde_json::to_value(engine.store.config().plan(&plan).unwrap()).unwrap();
    document["replicas"] = json!([{"storage": far, "path": "copy"}]);
    let copy = engine.store.save_plan(Some(&plan), &document).await.unwrap().replicas[0]
        .id
        .clone();
    let of = |repo: &str| engine.store.target(engine.store.config().repo(repo).unwrap(), None).unwrap();
    let (init, never) = (["init".to_string()], CancellationToken::new());
    let made = engine.restic.run(&of(&copy), &init, None, None, None, false, &never).await;
    assert_eq!(made.unwrap().exit_code, 0);
    let ids = async |repo: &str| -> Vec<String> {
        let own = format!("--tag=qr-plan-{plan}");
        let listed = engine.restic.json(&of(repo), &["snapshots", &own], &never).await.unwrap();
        let ids = listed
            .as_array()
            .unwrap()
            .iter()
            .map(|one| one["id"].as_str().unwrap().to_string());
        ids.collect()
    };
    let file = dir.path().join("data/docs/a.txt");
    let backup = async |words: &str| {
        std::fs::write(&file, words).unwrap();
        let op = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await;
        assert_eq!(op.status(), SUCCESS, "{:?}", op.with_log());
        op
    };
    backup("of last month").await;
    let oldest = ids(&repo).await[0].clone();
    // A week of work that is in no backup, and a restore that was not what one wanted.
    std::fs::write(&file, "a week of work").unwrap();
    let docs = file.parent().unwrap();
    let back = json!({"snapshot": oldest, "paths": [docs], "into": "in_place", "existing": "replace", "backup_first": true});
    let op = run(&engine, RESTORE, &repo, None, back).await;
    assert_eq!(op.status(), SUCCESS, "{:?}", op.with_log());
    let before = op.row().summary.unwrap()["backup_snapshot"].as_str().unwrap().to_string();
    // The retention keeps two: the last ones of the four that follow, and the one of before besides.
    for words in ["one", "two", "three"] {
        backup(words).await;
    }
    let log = backup("four").await.with_log()["log"].to_string();
    let left = format!("Left for a week, to undo a restore: {}", &before[..8]);
    assert_eq!(log.matches(&left).count(), 2, "{log}");
    for repo in [&repo, &copy] {
        let there = ids(repo).await;
        assert_eq!(
            (there.len(), there.contains(&before), there.contains(&oldest)),
            (3, true, false),
            "{there:?}"
        );
    }
    let undo = json!({"snapshot": before, "paths": [docs], "into": "in_place", "existing": "replace", "backup_first": false});
    assert_eq!(run(&engine, RESTORE, &copy, None, undo).await.status(), SUCCESS);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "a week of work");
    // Where deletions wait it is not among those that do.
    engine.store.save_settings(&json!({"delete_delay": 24})).await.unwrap();
    backup("five").await;
    let waiting = engine.deletions.list().into_iter().filter(|one| one.repo == repo);
    let waiting = waiting.map(|one| one.snapshot).collect::<Vec<_>>();
    assert!(waiting.len() == 1 && !waiting.contains(&before), "{waiting:?}");
    // After the week it is one as the others.
    engine.history.set_meta(&format!("undo:{plan}"), "[]").unwrap();
    engine.store.save_settings(&json!({"delete_delay": 0})).await.unwrap();
    backup("six").await;
    assert!(!ids(&repo).await.contains(&before) && !ids(&copy).await.contains(&before));
}

#[tokio::test]
async fn restores_over_the_files_in_place() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, repo, plan) = setup(dir.path()).await;
    let store = Arc::clone(&engine.store);
    let docs = dir.path().join("data/docs");
    let shown = |path: &std::path::Path| path.to_string_lossy().into_owned();
    let read = |name: &str| std::fs::read_to_string(docs.join(name)).unwrap_or_default();
    std::fs::write(docs.join("b.txt"), "second").unwrap();
    let mut document = serde_json::to_value(store.config().plan(&plan).unwrap()).unwrap();
    document["excludes"] = json!(["*.tmp"]);
    store.save_plan(Some(&plan), &document).await.unwrap();
    let backup = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await;
    assert_eq!(backup.status(), SUCCESS, "{:?}", backup.with_log());
    let first = backup.row().summary.unwrap()["snapshot_id"].as_str().unwrap().to_string();
    // Since then: a file rewritten, one removed, one added, one the plan leaves out.
    std::fs::write(docs.join("a.txt"), "changed").unwrap();
    std::fs::remove_file(docs.join("b.txt")).unwrap();
    std::fs::write(docs.join("new.txt"), "new").unwrap();
    std::fs::write(docs.join("scratch.tmp"), "left out").unwrap();
    let ask = |paths: Value, extra: Value| {
        let mut data = json!({"snapshot": first, "paths": paths, "into": "in_place"});
        data.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        data
    };
    // Keeping what is there: only the missing file comes back.
    let op = run(&engine, RESTORE, &repo, None, ask(json!([docs]), json!({"existing": "keep"}))).await;
    assert_eq!(op.status(), SUCCESS, "{:?}", op.with_log());
    assert_eq!(
        (read("a.txt"), read("b.txt"), read("new.txt")),
        ("changed".into(), "second".into(), "new".into())
    );
    let summary = op.row().summary.unwrap();
    assert_eq!((&summary["into"], &summary["existing"]), (&json!("in_place"), &json!("keep")));
    // One file put back, the one in place kept beside it.
    let one = ask(
        json!([docs.join("a.txt")]),
        json!({"existing": "replace", "keep_current": true}),
    );
    let op = run(&engine, RESTORE, &repo, None, one).await;
    assert_eq!(op.status(), SUCCESS, "{:?}", op.with_log());
    assert_eq!(read("a.txt"), "hello");
    let kept = op.row().summary.unwrap()["kept"][0].as_str().unwrap().to_string();
    assert!(
        kept.starts_with(&format!("{}.before-restore-", shown(&docs.join("a.txt")))),
        "{kept}"
    );
    assert_eq!(std::fs::read_to_string(&kept).unwrap(), "changed");
    // A rollback, with a backup first: what the snapshot does not hold is deleted, what
    // the plan leaves out is not, and the backup made first can bring the rest back.
    std::fs::write(docs.join("a.txt"), "changed again").unwrap();
    let rollback = ask(json!([docs]), json!({"existing": "rollback", "backup_first": true}));
    let op = run(&engine, RESTORE, &repo, None, rollback).await;
    assert_eq!(op.status(), SUCCESS, "{:?}", op.with_log());
    assert_eq!((read("a.txt"), read("b.txt")), ("hello".into(), "second".into()));
    assert!(!docs.join("new.txt").exists() && !std::path::Path::new(&kept).exists());
    assert_eq!(read("scratch.tmp"), "left out");
    let summary = op.row().summary.unwrap();
    assert_eq!(summary["files_deleted"], 2, "{summary}");
    let before = summary["backup_snapshot"].as_str().unwrap().to_string();
    assert_ne!(before, first);
    let undo = json!({"snapshot": before, "paths": [docs], "into": "in_place", "existing": "rollback"});
    let op = run(&engine, RESTORE, &repo, None, undo).await;
    assert_eq!(op.status(), SUCCESS, "{:?}", op.with_log());
    assert_eq!((read("a.txt"), read("new.txt")), ("changed again".into(), "new".into()));
    // Two folders made since, one with a file the plan leaves out: restic would delete both
    // whole, whatever is inside. The one that holds what no backup has is kept as it is, and
    // named; the other goes.
    std::fs::create_dir_all(docs.join("build/out")).unwrap();
    std::fs::write(docs.join("build/out/scratch.tmp"), "never in a backup").unwrap();
    std::fs::write(docs.join("build/notes.txt"), "made since").unwrap();
    std::fs::create_dir_all(docs.join("gone")).unwrap();
    std::fs::write(docs.join("gone/x.txt"), "made since").unwrap();
    let again = json!({"snapshot": before, "paths": [docs], "into": "in_place", "existing": "rollback"});
    let op = run(&engine, RESTORE, &repo, None, again).await;
    assert_eq!(op.status(), SUCCESS, "{:?}", op.with_log());
    assert_eq!(read("build/out/scratch.tmp"), "never in a backup");
    assert_eq!(read("build/notes.txt"), "made since");
    assert!(!docs.join("gone").exists());
    let summary = op.row().summary.unwrap();
    assert_eq!(
        (&summary["spared"], &summary["files_deleted"]),
        (&json!([docs.join("build")]), &json!(2)),
        "{summary}"
    );
    assert!(format!("{:?}", op.with_log()).contains("Kept though the snapshot does not hold it"));
    std::fs::remove_dir_all(docs.join("build")).unwrap();
    // Only inside what the plan backs up; and nothing found is a failure, not a success.
    let outside = ask(json!([dir.path().join("inplace/x")]), json!({}));
    assert_eq!(
        run(&engine, RESTORE, &repo, None, outside).await.error_code().as_deref(),
        Some("restore_outside_plan")
    );
    let none = ask(json!([docs.join("never-there.txt")]), json!({"existing": "replace"}));
    assert_eq!(
        run(&engine, RESTORE, &repo, None, none).await.error_code().as_deref(),
        Some("restore_nothing")
    );
    // A file that is there but not in the snapshot: set aside, then back in its place,
    // since nothing was restored over it.
    let absent = ask(
        json!([docs.join("new.txt")]),
        json!({"existing": "replace", "keep_current": true}),
    );
    let op = run(&engine, RESTORE, &repo, None, absent).await;
    assert_eq!(op.error_code().as_deref(), Some("restore_nothing"), "{:?}", op.with_log());
    assert_eq!(read("new.txt"), "new");
    assert!(op.row().summary.unwrap().get("kept").is_none());
    let beside = std::fs::read_dir(&docs).unwrap().flatten();
    assert!(
        !beside
            .into_iter()
            .any(|e| e.file_name().to_string_lossy().starts_with("new.txt.before-restore-"))
    );
    // Two files, the second with a name too long for the one it would be kept under:
    // nothing is restored, and the first is back in its place.
    let long = docs.join("n".repeat(240));
    std::fs::write(&long, "long").unwrap();
    std::fs::write(docs.join("first.txt"), "of today").unwrap();
    let both = ask(
        json!([docs.join("first.txt"), long]),
        json!({"existing": "replace", "keep_current": true}),
    );
    let op = run(&engine, RESTORE, &repo, None, both).await;
    assert_eq!(op.error_code().as_deref(), Some("restore_keep_failed"), "{:?}", op.with_log());
    assert_eq!(read("first.txt"), "of today");
    assert!(op.row().summary.is_none_or(|summary| summary.get("kept").is_none()));
    std::fs::remove_file(&long).unwrap();
    std::fs::remove_file(docs.join("first.txt")).unwrap();
    // Into a folder chosen, straight into it, over what it holds.
    let folder = dir.path().join("inplace/back/here");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("a.txt"), "old copy").unwrap();
    let into = |existing: &str| {
        json!({"snapshot": first, "paths": [docs.join("a.txt"), docs.join("b.txt")], "into": "folder", "folder": folder,
            "existing": existing, "full_paths": false})
    };
    let op = run(&engine, RESTORE, &repo, None, into("keep")).await;
    assert_eq!(op.status(), SUCCESS, "{:?}", op.with_log());
    let held = |name: &str| std::fs::read_to_string(folder.join(name)).unwrap_or_default();
    assert_eq!((held("a.txt"), held("b.txt")), ("old copy".into(), "second".into()));
    let op = run(&engine, RESTORE, &repo, None, into("replace")).await;
    assert_eq!(op.status(), SUCCESS, "{:?}", op.with_log());
    assert_eq!(held("a.txt"), "hello");
    let elsewhere = json!({"snapshot": first, "paths": [docs], "into": "folder", "folder": dir.path().join("restore/x")});
    assert_eq!(
        run(&engine, RESTORE, &repo, None, elsewhere).await.error_code().as_deref(),
        Some("restore_outside_inplace")
    );
}

/// A plan of a folder with one file in it, "hello", backed up once in its repository and in a copy; what a
/// restore of it in place is asked with.
async fn plan_with_a_copy(dir: &std::path::Path) -> (Arc<Engine>, [String; 2], Value) {
    plan_with_a_copy_by(dir, fake_restic(dir).0).await
}

/// The same, with a restic of its own.
async fn plan_with_a_copy_by(dir: &std::path::Path, restic: Restic) -> (Arc<Engine>, [String; 2], Value) {
    let (engine, _, _) = setup_by(dir, store_in(dir), restic).await;
    let near = engine.store.config().storages[0].id.clone();
    let far = local_storage(&engine.store, dir, "far").await;
    let docs = dir.join("data/docs");
    let extra = json!({"paths": [docs], "replicas": [{"storage": far, "path": "copy"}]});
    let plan = plan_on(&engine.store, dir, &near, "docs", extra).await;
    let repos = [plan.id.clone(), plan.replicas[0].id.clone()];
    for repo in &repos {
        let target = engine.store.target(engine.store.config().repo(repo).unwrap(), None).unwrap();
        let never = CancellationToken::new();
        let made = engine
            .restic
            .run(&target, &["init".to_string()], None, None, None, false, &never)
            .await;
        assert_eq!(made.unwrap().exit_code, 0);
    }
    let made = run(&engine, BACKUP, &plan.id, Some(&plan.id), Value::Null).await;
    assert_eq!(made.status(), SUCCESS, "{:?}", made.with_log());
    let snapshot = made.row().summary.unwrap()["snapshot_id"].clone();
    let back =
        json!({"snapshot": snapshot, "paths": [docs], "into": "in_place", "existing": "rollback", "backup_first": true});
    (engine, repos, back)
}

/// Wait for an operation that has to end soon: in some tenths of a second, and more on a machine that is busy.
async fn soon(op: &Operation) -> (String, Value) {
    let ended = tokio::time::timeout(Duration::from_secs(60), op.finished()).await;
    assert!(ended.is_ok(), "still under way: {}", op.with_log());
    (op.status(), op.with_log())
}

/// A folder deleted by mistake comes back at once, with a backup asked first: there is nothing to back up,
/// and nothing that the restore could take away. With another folder of the plan there, that is backed up.
#[tokio::test]
async fn a_folder_that_was_deleted_comes_back_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, [repo, _], back) = plan_with_a_copy(dir.path()).await;
    let (docs, more) = (dir.path().join("data/docs"), dir.path().join("data/more"));
    let read = || std::fs::read_to_string(docs.join("a.txt")).unwrap_or_default();
    let restored = async || soon(&engine.submit(RESTORE, &repo, None, "manual", back.clone()).await.unwrap()).await;
    std::fs::remove_dir_all(&docs).unwrap();
    let (status, told) = restored().await;
    assert_eq!((status.as_str(), read().as_str()), (SUCCESS, "hello"), "{told}");
    assert!(
        told["log"]
            .to_string()
            .contains("Nothing to back up first: none of the plan's folders is there")
    );
    let mut document = serde_json::to_value(engine.store.config().plan(&repo).unwrap()).unwrap();
    std::fs::create_dir_all(&more).unwrap();
    std::fs::write(more.join("b.txt"), "more").unwrap();
    document["paths"] = json!([docs, more]);
    engine.store.save_plan(Some(&repo), &document).await.unwrap();
    std::fs::remove_dir_all(&docs).unwrap();
    let (status, told) = restored().await;
    assert_eq!((status.as_str(), read().as_str()), (SUCCESS, "hello"), "{told}");
    assert!(told["summary"]["backup_snapshot"].is_string());
    // One that fails is told at once, not tried again, and nothing is written.
    std::fs::write(docs.join("a.txt"), "since then").unwrap();
    std::fs::write(dir.path().join("says-backup"), "Fatal: the server is on fire").unwrap();
    let (_, told) = restored().await;
    assert_eq!(
        (&told["error_code"], read().as_str()),
        (&json!("restore_backup_failed"), "since then")
    );
    assert!(told["error"].as_str().unwrap().contains("the server is on fire"), "{told}");
    let first = engine.history.get(told["id"].as_i64().unwrap() + 1).unwrap().unwrap();
    assert!(!first.log.unwrap().iter().any(|line| line.contains("trying again in")));
}

/// A backup of the plan that read none of its files yet gives way to a restore in place, and is made again
/// after it: one that waits for its next try, for its turn, or for a server that does not answer. It would
/// hold the files for as long, and somebody waits for the restore. It does not to a restore elsewhere.
#[tokio::test]
async fn a_backup_that_read_nothing_gives_way_to_a_restore() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, [repo, copy], back) = plan_with_a_copy(dir.path()).await;
    let docs = dir.path().join("data/docs");
    let (says, silent) = (
        dir.path().join("says-backup"),
        dir.path().join("repos/disk/docs/never-answers"),
    );
    let listed = engine.store.target(engine.store.config().repo(&copy).unwrap(), None).unwrap();
    let listed = engine
        .restic
        .json(&listed, &["snapshots"], &CancellationToken::new())
        .await
        .unwrap();
    let mut from_copy = back.clone();
    from_copy["snapshot"] = listed[0]["id"].clone();
    from_copy["backup_first"] = json!(false);
    let night = async || {
        engine
            .submit(BACKUP, &repo, Some(&repo), "schedule", Value::Null)
            .await
            .unwrap()
    };
    let after = async |op: Arc<Operation>, from: &str, ask: &Value| {
        std::fs::write(docs.join("a.txt"), "since then").unwrap();
        let (status, told) = soon(&engine.submit(RESTORE, from, None, "manual", ask.clone()).await.unwrap()).await;
        assert_eq!(status, SUCCESS, "{told}");
        assert_eq!(std::fs::read_to_string(docs.join("a.txt")).unwrap(), "hello");
        assert_eq!(op.status(), CANCELLED);
        let why = "Stopped: a restore of this plan waits, and it is made again after";
        assert!(op.with_log()["log"].to_string().contains(why), "{:?}", op.with_log());
        let again = engine
            .status("")
            .into_iter()
            .find(|one| one["kind"] == BACKUP)
            .expect("made again");
        assert_eq!(again["trigger"], "schedule");
        engine.active(again["id"].as_i64().unwrap()).unwrap()
    };
    // Its next try is ten minutes away.
    std::fs::write(&says, "Fatal: the server is on fire").unwrap();
    let op = night().await;
    while !lock(&op.state).progress.contains_key("retry_at") {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    std::fs::remove_file(&says).unwrap();
    let root = dir.path().join("restore").to_string_lossy().into_owned();
    let elsewhere = json!({"snapshot": back["snapshot"], "paths": [docs], "root": root, "name": "elsewhere"});
    assert_eq!(run(&engine, RESTORE, &repo, None, elsewhere).await.status(), SUCCESS);
    assert!(lock(&op.state).progress.contains_key("retry_at"));
    let again = after(op, &repo, &back).await;
    assert_eq!(soon(&again).await.0, SUCCESS);
    // The server is there and does not answer any more.
    std::fs::write(&silent, "").unwrap();
    let op = night().await;
    while lock(&op.state).phase != "backup" {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let again = after(op, &copy, &from_copy).await;
    std::fs::remove_file(&silent).unwrap();
    assert!(engine.cancel(again.id).await);
    // Another operation has the repository for itself.
    let held = engine.repo_lock(&repo).write_owned().await;
    let op = night().await;
    // It has the files from here on; before, it would only come after the restore.
    let files = Arc::clone(lock(&engine.files).entry(repo.clone()).or_default());
    while files.try_write().is_ok() {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let again = after(op, &copy, &from_copy).await;
    drop(held);
    assert_eq!(soon(&again).await.0, SUCCESS);
}

/// One that reads the files is waited for, days perhaps when it is the first, and the restore says so; not
/// once they are read: its copies may go on for as long. Nor is one of another plan. Another restore of the
/// plan in place is.
#[tokio::test]
async fn a_restore_waits_while_the_files_are_read() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, [repo, _], mut back) = plan_with_a_copy(dir.path()).await;
    back["backup_first"] = json!(false);
    let ask = async || engine.submit(RESTORE, &repo, None, "manual", back.clone()).await.unwrap();
    let night = async || {
        engine
            .submit(BACKUP, &repo, Some(&repo), "schedule", Value::Null)
            .await
            .unwrap()
    };
    let phase = async |op: &Operation, wanted: &str| {
        while lock(&op.state).phase != wanted {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    let disk = engine.store.config().storages[0].id.clone();
    let another = plan_on(&engine.store, dir.path(), &disk, "another", json!({})).await.id;
    let late = json!({"delay": 600});
    let another = engine
        .submit(BACKUP, &another, Some(&another), "schedule", late)
        .await
        .unwrap();
    let (status, told) = soon(&*ask().await).await;
    assert_eq!((status.as_str(), another.status().as_str()), (SUCCESS, QUEUED), "{told}");
    assert!(!told["log"].to_string().contains("Waiting for operation"));
    let slow = dir.path().join("backup-slow");
    std::fs::write(&slow, "2").unwrap();
    let long = night().await;
    while lock(&long.state).progress.is_empty() {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let op = ask().await;
    phase(&op, "waits_plan").await;
    let (status, told) = soon(&op).await;
    assert_eq!((status.as_str(), soon(&long).await.0.as_str()), (SUCCESS, SUCCESS), "{told}");
    let waited = format!("Waiting for operation {} (backup) of the plan to end", long.id);
    assert!(told["log"].to_string().contains(&waited), "{told}");
    assert_eq!(another.status(), QUEUED);
    assert!(engine.cancel(another.id).await);
    std::fs::remove_file(&slow).unwrap();
    // The copy's server does not answer: the files were read long before.
    std::fs::write(dir.path().join("repos/far/copy/never-answers"), "").unwrap();
    let long = night().await;
    phase(&long, "replicas").await;
    let (status, told) = soon(&*ask().await).await;
    assert_eq!((status.as_str(), long.status().as_str()), (SUCCESS, RUNNING), "{told}");
    assert!(engine.cancel(long.id).await);
    // With a command to come after the backup, which may start what uses the files, it waits for that too.
    let hooks = dir.path().join("hooks");
    std::fs::set_permissions(&hooks, std::fs::Permissions::from_mode(0o755)).unwrap();
    program(&hooks.join("starts.sh"), "#!/bin/sh\n");
    let mut document = serde_json::to_value(engine.store.config().plan(&repo).unwrap()).unwrap();
    document["hooks"] = json!({"after": "starts.sh"});
    engine.store.save_plan(Some(&repo), &document).await.unwrap();
    let long = night().await;
    phase(&long, "replicas").await;
    let op = ask().await;
    phase(&op, "waits_plan").await;
    assert!(engine.cancel(long.id).await);
    assert_eq!(soon(&op).await.0, SUCCESS);
    let held = engine.repo_lock(&repo).write_owned().await;
    let one = ask().await;
    phase(&one, "restore").await;
    let two = ask().await;
    phase(&two, "waits_plan").await;
    drop(held);
    let (told, waited) = (
        soon(&two).await,
        format!("Waiting for operation {} (restore) of the plan", one.id),
    );
    assert!(told.0 == SUCCESS && told.1["log"].to_string().contains(&waited), "{told:?}");
    assert_eq!(soon(&one).await.0, SUCCESS);
    // The backup that one waits for does not give way to the other.
    let held = engine.repo_lock(&repo).write_owned().await;
    let mut first = back.clone();
    first["backup_first"] = json!(true);
    let one = engine.submit(RESTORE, &repo, None, "manual", first).await.unwrap();
    phase(&one, "backup_first").await;
    let two = ask().await;
    phase(&two, "waits_plan").await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    drop(held);
    for op in [&one, &two] {
        let (status, told) = soon(op).await;
        assert_eq!(status, SUCCESS, "{told}");
    }
}

/// The backup made before a restore in place is of the files as they are when the restore is asked for: not
/// the one under way, that may have read them hours before, whether it reads them still or makes its copies.
/// It waits for no place, and leaves its copies to another one; so does a backup made beside a long copy.
#[tokio::test]
async fn the_backup_before_a_restore_is_of_now() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, [repo, copy], back) = plan_with_a_copy(dir.path()).await;
    let note = dir.path().join("data/docs/a.txt");
    engine.store.save_settings(&json!({"max_concurrent": 1})).await.unwrap();
    engine.resize();
    let restored = async |long: &Operation| {
        std::fs::write(&note, "since then").unwrap();
        let (status, told) = soon(&engine.submit(RESTORE, &repo, None, "manual", back.clone()).await.unwrap()).await;
        assert_eq!(status, SUCCESS, "{told}");
        assert_eq!(std::fs::read_to_string(&note).unwrap(), "hello");
        let made = told["summary"]["backup_operation"].as_i64().unwrap();
        assert_ne!(made, long.id, "{told}");
        // Restoring its snapshot undoes the restore.
        let undo = json!({"snapshot": told["summary"]["backup_snapshot"], "paths": back["paths"], "into": "in_place", "existing": "rollback"});
        let undone = run(&engine, RESTORE, &repo, None, undo).await;
        assert_eq!(undone.status(), SUCCESS, "{} {told}", undone.with_log());
        assert_eq!(std::fs::read_to_string(&note).unwrap(), "since then");
        engine.history.get(made).unwrap().unwrap()
    };
    let night = async || {
        std::fs::write(&note, "of the night").unwrap();
        engine
            .submit(BACKUP, &repo, Some(&repo), "schedule", Value::Null)
            .await
            .unwrap()
    };
    // It reads the files, and has read them as they were.
    let slow = dir.path().join("backup-slow");
    std::fs::write(&slow, "1").unwrap();
    let long = night().await;
    while lock(&long.state).progress.is_empty() {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    restored(&long).await;
    assert_eq!(soon(&long).await.0, SUCCESS);
    std::fs::remove_file(&slow).unwrap();
    // It has read them, and its copy goes on for days, with the only place there is.
    let copying = dir.path().join("copy-waits");
    std::fs::write(&copying, "").unwrap();
    let long = night().await;
    while lock(&long.state).phase != "replicas" {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let first = restored(&long).await;
    // So does the one of the next night, that has a place to wait for.
    engine.store.save_settings(&json!({"max_concurrent": 2})).await.unwrap();
    engine.resize();
    let (status, told) = soon(&*night().await).await;
    assert_eq!((status.as_str(), long.status().as_str()), (SUCCESS, RUNNING), "{told}");
    let left = format!(
        "Its retention and its copies are left to operation {}, which is at its own",
        long.id
    );
    let made = [
        first.row.summary.unwrap()["snapshot_id"].clone(),
        told["summary"]["snapshot_id"].clone(),
    ];
    for log in [first.log.unwrap().join("\n"), told["log"].to_string()] {
        assert!(log.contains(&left) && !log.contains("Copying to"), "{log}");
    }
    // One of another plan has nothing to do with it.
    let disk = engine.store.config().storages[0].id.clone();
    let another = plan_on(&engine.store, dir.path(), &disk, "another", json!({})).await.id;
    let there = engine
        .store
        .target(engine.store.config().repo(&another).unwrap(), None)
        .unwrap();
    let init = engine
        .restic
        .run(&there, &["init".into()], None, None, None, false, &CancellationToken::new())
        .await;
    assert_eq!(init.unwrap().exit_code, 0);
    let other = run(&engine, BACKUP, &another, Some(&another), Value::Null).await;
    let (status, told) = soon(&other).await;
    assert!(status == SUCCESS && !told["log"].to_string().contains("left to"), "{told}");
    // All this time the copy has what it had, and lacks what that one made since then.
    let known = || -> Value {
        let kept = engine.history.get_meta(&format!("copy:{copy}")).unwrap().unwrap();
        serde_json::from_str(&kept).unwrap()
    };
    let there_are = || super::elsewhere::made_here(&engine.history, &repo);
    let (all, own) = (there_are(), lock(&long.state).made.unwrap());
    let at_work = known();
    assert!(
        at_work["lacks"] == own && at_work["has"].as_i64().is_some_and(|has| has < own),
        "{at_work} of {all:?}"
    );
    // Which takes them in the copy once it has made its own, and not without end: what is made while it does is
    // left to the next one.
    let again = dir.path().join("stats-waits");
    std::fs::write(&again, "").unwrap();
    std::fs::remove_file(&copying).unwrap();
    while !long.with_log()["log"].to_string().contains("Once more") {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // Until then the copy has what there was when it began, and lacks the first of those made beside it.
    let next = all[all.iter().position(|made| *made == own).unwrap() + 1];
    assert_eq!(known(), json!({"has": own, "lacks": next}), "{all:?}");
    let (status, told) = soon(&*night().await).await;
    let left = format!("left to the next backup: operation {} is still at its own", long.id);
    assert!(status == SUCCESS && told["log"].to_string().contains(&left), "{told}");
    std::fs::remove_file(&again).unwrap();
    let (status, told) = soon(&long).await;
    assert_eq!(status, SUCCESS, "{told}");
    assert_eq!(known(), json!({"has": there_are().last(), "lacks": null}));
    let log = told["log"].to_string();
    assert_eq!(
        (log.matches("Once more").count(), log.matches("Copying to").count()),
        (1, 2),
        "{log}"
    );
    let copy = engine.store.target(engine.store.config().repo(&copy).unwrap(), None).unwrap();
    let there = engine
        .restic
        .json(&copy, &["snapshots"], &CancellationToken::new())
        .await
        .unwrap();
    for one in made {
        assert!(there.as_array().unwrap().iter().any(|there| there["id"] == one), "{there}");
    }
}

/// A backup made beside a long copy lacks a folder that the older ones have: they stay, though it is the
/// earlier one, that lacked nothing, that sees to the retention for it.
#[tokio::test]
async fn what_a_backup_made_beside_another_lacks_stays() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, [repo, _], _) = plan_with_a_copy(dir.path()).await;
    let more = dir.path().join("data/more");
    std::fs::create_dir_all(&more).unwrap();
    std::fs::write(more.join("b.txt"), "more").unwrap();
    let mut document = serde_json::to_value(engine.store.config().plan(&repo).unwrap()).unwrap();
    document["paths"].as_array_mut().unwrap().push(json!(more));
    document["retention"] = json!({"keep_last": 1});
    engine.store.save_plan(Some(&repo), &document).await.unwrap();
    let night = async || {
        engine
            .submit(BACKUP, &repo, Some(&repo), "schedule", Value::Null)
            .await
            .unwrap()
    };
    let copying = dir.path().join("copy-waits");
    std::fs::write(&copying, "").unwrap();
    let long = night().await;
    while lock(&long.state).phase != "replicas" {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    std::fs::remove_dir_all(&more).unwrap();
    let (status, told) = soon(&*night().await).await;
    assert!(
        status == WARNING && told["log"].to_string().contains("left to operation"),
        "{told}"
    );
    std::fs::remove_file(&copying).unwrap();
    let (status, told) = soon(&long).await;
    let log = told["log"].to_string();
    assert!(
        status == SUCCESS && log.contains("Once more") && log.contains(RETENTION_WAITS),
        "{told}"
    );
    let target = engine.store.target(engine.store.config().repo(&repo).unwrap(), None).unwrap();
    let there = engine
        .restic
        .json(&target, &["snapshots"], &CancellationToken::new())
        .await
        .unwrap();
    let whole = &told["summary"]["snapshot_id"];
    assert!(there.as_array().unwrap().iter().any(|one| one["id"] == *whole), "{there}");
}

/// Nor does a backup wait for a long restore, with what its own command stopped standing still: the retention
/// and the configurations of before are left to another one.
#[tokio::test]
async fn a_backup_does_not_wait_for_a_long_restore() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, [repo, _], back) = plan_with_a_copy(dir.path()).await;
    let waits = dir.path().join("restore-waits");
    std::fs::write(&waits, "").unwrap();
    let root = dir.path().join("restore").to_string_lossy().into_owned();
    let elsewhere = json!({"snapshot": back["snapshot"], "paths": back["paths"], "root": root, "name": "long"});
    let long = engine.submit(RESTORE, &repo, None, "manual", elsewhere).await.unwrap();
    while long.status() != RUNNING {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    engine
        .store
        .save_settings(&json!({"instance_name": "another"}))
        .await
        .unwrap();
    // Nor does who looks, behind a check that waits for the restore.
    let check = engine.submit(CHECK, &repo, None, "schedule", Value::Null).await.unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    let turns = engine.turns(&repo);
    let looks = tokio::time::timeout(Duration::from_secs(5), turns.share_first()).await;
    assert!(looks.is_ok() && check.status() == QUEUED);
    drop(looks);
    assert!(engine.cancel(check.id).await);
    let night = engine
        .submit(BACKUP, &repo, Some(&repo), "schedule", Value::Null)
        .await
        .unwrap();
    let (status, told) = soon(&night).await;
    let log = told["log"].to_string();
    assert_eq!((status.as_str(), long.status().as_str()), (SUCCESS, RUNNING), "{told}");
    assert!(
        log.contains("Retention left to the next backup") && log.contains("Configuration saved in"),
        "{log}"
    );
    std::fs::remove_file(&waits).unwrap();
    assert_eq!(soon(&long).await.0, SUCCESS);
}

/// A check that waits for a long operation, as the first copy to a server far away, does not have the restores
/// wait behind it; one that has the repository alone is waited for, and the restore says which it is.
#[tokio::test]
async fn a_restore_goes_before_a_check_that_waits() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, [repo, _], back) = plan_with_a_copy(dir.path()).await;
    let far = dir.path().join("repos/far/copy/never-answers");
    std::fs::write(&far, "").unwrap();
    let long = engine
        .submit(BACKUP, &repo, Some(&repo), "schedule", Value::Null)
        .await
        .unwrap();
    while lock(&long.state).phase != "replicas" {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let check = engine.submit(CHECK, &repo, None, "schedule", Value::Null).await.unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    let root = dir.path().join("restore").to_string_lossy().into_owned();
    let elsewhere = |name: &str| json!({"snapshot": back["snapshot"], "paths": back["paths"], "root": root, "name": name});
    for ask in [elsewhere("one"), back.clone()] {
        let (status, told) = soon(&engine.submit(RESTORE, &repo, None, "manual", ask).await.unwrap()).await;
        assert_eq!(status, SUCCESS, "{told}");
        assert!(!told["log"].to_string().contains("Waiting for operation"), "{told}");
        assert_eq!((long.status().as_str(), check.status().as_str()), (RUNNING, QUEUED));
    }
    // A prune that has it alone is waited for, whatever is asked.
    std::fs::write(dir.path().join("prune-waits"), "").unwrap();
    assert!(engine.cancel(check.id).await && engine.cancel(long.id).await);
    let check = engine.submit(PRUNE, &repo, None, "schedule", Value::Null).await.unwrap();
    while check.status() != RUNNING {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let ask = async |ask: Value| engine.submit(RESTORE, &repo, None, "manual", ask).await.unwrap();
    let mut in_place = back.clone();
    in_place["backup_first"] = json!(false);
    let waiting = [ask(elsewhere("two")).await, ask(in_place).await];
    for op in &waiting {
        while lock(&op.state).phase != "waits_repository" {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
    // What it does is said again, once its turn has come.
    std::fs::write(dir.path().join("repos/disk/docs/never-answers"), "").unwrap();
    assert!(engine.cancel(check.id).await);
    let named = format!(
        "Waiting for operation {} (prune) to end: it has the repository alone",
        check.id
    );
    for (op, phase) in waiting.iter().zip(["", "restore"]) {
        // The disks have a moment of their own before it begins.
        while ["waits_repository", "settles"].contains(&lock(&op.state).phase.as_str()) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!((op.status().as_str(), lock(&op.state).phase.as_str()), (RUNNING, phase));
        assert!(op.with_log()["log"].to_string().contains(&named), "{:?}", op.with_log());
        assert!(engine.cancel(op.id).await);
    }
}

/// A check reads for hours, and writes nothing: files are restored meanwhile, without a lock, which restic would
/// not have. Whoever writes waits for it, also the backup that a restore asks for first; and a prune waits for
/// the restore that began beside it.
#[tokio::test]
async fn files_are_restored_beside_a_check() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, [repo, _], back) = plan_with_a_copy(dir.path()).await;
    let (restic, lines) = fake_restic(dir.path());
    let logs = LogBuffer::new(1000, false);
    let (store, tmp) = (Arc::clone(&engine.store), dir.path().join("tmp"));
    let engine = Engine::new(store, Arc::new(restic), logs, "testhost", tmp, false);
    let at = |name: &str| dir.path().join(name);
    let restores = || -> Vec<bool> {
        let lines = lines.lock().unwrap();
        let of_it = lines.iter().filter(|line| line.contains(" restore "));
        of_it.map(|line| line.contains(" restore --no-lock ")).collect()
    };
    let root = at("restore").to_string_lossy().into_owned();
    let elsewhere = |name: &str| json!({"snapshot": back["snapshot"], "paths": back["paths"], "root": root, "name": name});
    let ask = async |ask: Value| engine.submit(RESTORE, &repo, None, "manual", ask).await.unwrap();
    std::fs::write(at("check-waits"), "").unwrap();
    let check = engine.submit(CHECK, &repo, None, "schedule", Value::Null).await.unwrap();
    while check.status() != RUNNING {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    std::fs::write(at("data/docs/a.txt"), "changed").unwrap();
    let mut in_place = back.clone();
    in_place["backup_first"] = json!(false);
    for one in [elsewhere("one"), in_place] {
        let op = ask(one).await;
        let (status, told) = soon(&op).await;
        assert_eq!((status.as_str(), check.status().as_str()), (SUCCESS, RUNNING), "{told}");
        assert!(!told["log"].to_string().contains("Waiting for"), "{told}");
    }
    assert_eq!(std::fs::read_to_string(at("data/docs/a.txt")).unwrap(), "hello");
    assert!(
        restores().len() >= 2 && restores().iter().all(|without| *without),
        "{:?}",
        restores()
    );
    // With a backup first it waits, for that one writes.
    let after = ask(back.clone()).await;
    while lock(&after.state).phase != "backup_first" {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!((after.status().as_str(), check.status().as_str()), (RUNNING, RUNNING));
    // One that began beside the check goes on after it, and the prune that comes next waits for that.
    std::fs::write(at("restore-waits"), "").unwrap();
    let long = ask(elsewhere("long")).await;
    while restores().len() < 3 {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    std::fs::remove_file(at("check-waits")).unwrap();
    assert_eq!(soon(&check).await.0, SUCCESS);
    let prune = engine.submit(PRUNE, &repo, None, "schedule", Value::Null).await.unwrap();
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!((prune.status().as_str(), long.status().as_str()), (QUEUED, RUNNING));
    std::fs::remove_file(at("restore-waits")).unwrap();
    for op in [&long, &after, &prune] {
        let (status, told) = soon(op).await;
        assert_eq!(status, SUCCESS, "{told}");
    }
    // Once it is over, with a lock again.
    let from = restores().len();
    let two = ask(elsewhere("two")).await;
    assert_eq!(soon(&two).await.0, SUCCESS);
    assert_eq!(restores()[from..], [false]);
}

/// The plan's own command, which may stop what uses the files, runs once the turn of the backup has come, and
/// the plan is backed up as it is then. The backup keeps its turn while the command runs.
#[tokio::test]
async fn the_command_before_a_backup_waits_for_its_turn() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, repo, plan) = setup(dir.path()).await;
    let hooks = dir.path().join("hooks");
    std::fs::set_permissions(&hooks, std::fs::Permissions::from_mode(0o755)).unwrap();
    let ran = dir.path().join("ran");
    program(&hooks.join("stop.sh"), &format!("#!/bin/sh\ntouch {}\n", ran.display()));
    let more = dir.path().join("data/more");
    std::fs::create_dir_all(&more).unwrap();
    std::fs::write(more.join("b.txt"), "more").unwrap();
    let mut document = serde_json::to_value(engine.store.config().plan(&plan).unwrap()).unwrap();
    document["hooks"] = json!({"before": "stop.sh"});
    engine.store.save_plan(Some(&plan), &document).await.unwrap();
    engine.store.save_settings(&json!({"max_concurrent": 1})).await.unwrap();
    engine.resize();
    let never = CancellationToken::new();
    let place = engine.slot(BACKUP, &[], &never).await.unwrap();
    let op = engine
        .submit(BACKUP, &repo, Some(&plan), "schedule", Value::Null)
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!((op.status().as_str(), ran.exists()), (QUEUED, false), "{}", op.with_log());
    document = serde_json::to_value(engine.store.config().plan(&plan).unwrap()).unwrap();
    document["paths"].as_array_mut().unwrap().push(json!(more));
    engine.store.save_plan(Some(&plan), &document).await.unwrap();
    drop(place);
    let (status, told) = soon(&op).await;
    assert_eq!((status.as_str(), ran.exists()), (SUCCESS, true), "{told}");
    assert_eq!(told["summary"]["total_files_processed"], 3, "{told}");
    let (go, waits) = (dir.path().join("go"), dir.path().join("check-waits"));
    let body = format!("#!/bin/sh\nwhile [ ! -e {} ]; do sleep 0.05; done\n", go.display());
    program(&hooks.join("stop.sh"), &body);
    std::fs::write(&waits, "").unwrap();
    let op = engine
        .submit(BACKUP, &repo, Some(&plan), "schedule", Value::Null)
        .await
        .unwrap();
    while lock(&op.state).phase != "before_hook" {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let check = engine.submit(CHECK, &repo, None, "schedule", Value::Null).await.unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    std::fs::write(&go, "").unwrap();
    let made = async {
        while !lock(&op.state).summary.contains_key("snapshot_id") {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    assert!(
        tokio::time::timeout(Duration::from_secs(10), made).await.is_ok(),
        "{}",
        op.with_log()
    );
    std::fs::remove_file(&waits).unwrap();
    assert_eq!(
        (soon(&op).await.0.as_str(), soon(&check).await.0.as_str()),
        (SUCCESS, SUCCESS)
    );
}

#[tokio::test]
async fn a_restore_in_place_runs_its_hooks_and_holds_the_backups() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, repo, plan) = setup(dir.path()).await;
    let store = Arc::clone(&engine.store);
    let docs = dir.path().join("data/docs");
    let hooks = dir.path().join("hooks");
    std::fs::set_permissions(&hooks, std::fs::Permissions::from_mode(0o755)).unwrap();
    let log = dir.path().join("hooks.log");
    let script = |name: &str, body: &str| {
        let path = hooks.join(name);
        program(
            &path,
            &format!(
                "#!/bin/sh\necho \"$QUICKREST_EVENT $QUICKREST_ERROR\" >> {}\n{body}\n",
                log.display()
            ),
        );
    };
    script("note.sh", "");
    script("slow.sh", "sleep 1");
    script("fail.sh", "exit 3");
    let backup = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await;
    let first = backup.row().summary.unwrap()["snapshot_id"].as_str().unwrap().to_string();
    let set_hooks = async |before: &str| {
        let mut document = serde_json::to_value(store.config().plan(&plan).unwrap()).unwrap();
        document["hooks"] = json!({"restore_before": before, "restore_after": "note.sh"});
        store.save_plan(Some(&plan), &document).await.unwrap();
    };
    let restore = json!({"snapshot": first, "paths": [docs], "into": "in_place", "existing": "replace"});
    // Both hooks run around the restore; a backup of the plan asked meanwhile waits for its end.
    set_hooks("slow.sh").await;
    std::fs::write(docs.join("a.txt"), "changed").unwrap();
    let restoring = engine.submit(RESTORE, &repo, None, "manual", restore.clone()).await.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    let waiting = engine
        .submit(BACKUP, &repo, Some(&plan), "manual", Value::Null)
        .await
        .unwrap();
    restoring.finished().await;
    waiting.finished().await;
    assert_eq!(restoring.status(), SUCCESS, "{:?}", restoring.with_log());
    assert_eq!(waiting.status(), SUCCESS, "{:?}", waiting.with_log());
    assert!(waiting.row().started.unwrap() >= restoring.row().ended.unwrap());
    assert_eq!(std::fs::read_to_string(docs.join("a.txt")).unwrap(), "hello");
    assert_eq!(std::fs::read_to_string(&log).unwrap(), "restore_before \nrestore_after \n");
    // Not before its turn on the repository has come: a check of hours may be under way there.
    std::fs::write(docs.join("a.txt"), "changed").unwrap();
    std::fs::write(&log, "").unwrap();
    let held = engine.repo_lock(&repo).write_owned().await;
    let op = engine.submit(RESTORE, &repo, None, "manual", restore.clone()).await.unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(std::fs::read_to_string(&log).unwrap(), "", "{:?}", op.with_log());
    drop(held);
    assert_eq!(soon(&op).await.0, SUCCESS);
    assert_eq!(std::fs::read_to_string(&log).unwrap(), "restore_before \nrestore_after \n");
    // A failing hook before stops the restore with nothing written; the one after still runs.
    set_hooks("fail.sh").await;
    std::fs::write(docs.join("a.txt"), "changed").unwrap();
    std::fs::write(&log, "").unwrap();
    let op = run(&engine, RESTORE, &repo, None, restore.clone()).await;
    assert_eq!(op.error_code().as_deref(), Some("hook_failed"));
    assert_eq!(std::fs::read_to_string(docs.join("a.txt")).unwrap(), "changed");
    let said = std::fs::read_to_string(&log).unwrap();
    assert!(
        said.starts_with("restore_before \nrestore_after fail.sh exited with code 3"),
        "{said}"
    );
    // A restore into a new folder is not the plan's files: no hook.
    std::fs::write(&log, "").unwrap();
    let root = dir.path().join("restore").to_string_lossy().into_owned();
    let new = json!({"snapshot": first, "paths": [docs], "root": root, "name": "n1"});
    assert_eq!(run(&engine, RESTORE, &repo, None, new).await.status(), SUCCESS);
    assert_eq!(std::fs::read_to_string(&log).unwrap(), "");
}

/// A repository as opened with a password, whatever the vault says.
fn opened_with(engine: &Engine, repo: &str, password: &str) -> Target {
    let repo = engine.store.config().repo(repo).cloned().unwrap();
    Target {
        password: password.into(),
        ..engine.store.target(&repo, None).unwrap()
    }
}

/// Whether a password opens a repository.
async fn key_opens(engine: &Engine, repo: &str, password: &str) -> bool {
    engine
        .restic
        .json(
            &opened_with(engine, repo, password),
            &["snapshots"],
            &CancellationToken::new(),
        )
        .await
        .is_ok()
}

/// Take a key out of a repository from outside QuickRest, opening it with another.
async fn take_key_out(engine: &Engine, repo: &str, password: &str, with: &str) {
    let never = CancellationToken::new();
    let keys = engine
        .restic
        .json(&opened_with(engine, repo, password), &["key", "list"], &never)
        .await
        .unwrap();
    let used = keys.as_array().unwrap().iter().find(|key| key["current"] == true).unwrap();
    let args = ["key", "remove", used["id"].as_str().unwrap()].map(str::to_string);
    let removed = engine
        .restic
        .run(&opened_with(engine, repo, with), &args, None, None, None, false, &never)
        .await
        .unwrap();
    assert_eq!(removed.exit_code, 0);
}

/// The operation changes the key inside the repository and in the vault, whoever waits for it.
#[tokio::test]
async fn keys_change_inside_the_repository_and_in_the_vault() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, repo, _) = setup(dir.path()).await;
    let store = Arc::clone(&engine.store);
    let own = json!({"new": "brand-new-key-1", "own": true});
    let op = run(&engine, KEY, &repo, None, own).await;
    assert_eq!(op.status(), SUCCESS, "{:?}", op.with_log());
    assert_eq!(*lock(&op.params), Value::Null);
    assert!(
        std::fs::read_dir(dir.path().join("tmp")).unwrap().next().is_none(),
        "the key file is removed"
    );
    assert_eq!(store.vault().repo_password(&repo), "brand-new-key-1");
    assert!(store.config().repo(&repo).unwrap().own_key);
    assert!(key_opens(&engine, &repo, "brand-new-key-1").await);
    assert!(!key_opens(&engine, &repo, "global-key-123").await, "the old key is removed");
    assert_eq!(run(&engine, STATS, &repo, None, Value::Null).await.status(), SUCCESS);
    // Read again from the disk, it is there.
    assert_eq!(store_in(dir.path()).vault().repo_password(&repo), "brand-new-key-1");
    // Back to the global key: the vault keeps no key of its own.
    let global = json!({"new": "global-key-123", "own": false});
    let op = run(&engine, KEY, &repo, None, global).await;
    assert_eq!(op.status(), SUCCESS, "{:?}", op.with_log());
    assert_eq!(store.vault().repo_password(&repo), "");
    assert!(!store.config().repo(&repo).unwrap().own_key);
    assert!(key_opens(&engine, &repo, "global-key-123").await);
    assert!(!key_opens(&engine, &repo, "brand-new-key-1").await);
    // The key it has already, as its own: only the vault changes.
    let same = json!({"new": "global-key-123", "own": true});
    let op = run(&engine, KEY, &repo, None, same).await;
    assert_eq!(op.status(), SUCCESS, "{:?}", op.with_log());
    assert!(store.config().repo(&repo).unwrap().own_key);
    assert!(key_opens(&engine, &repo, "global-key-123").await);
    let none = run(&engine, KEY, &repo, None, Value::Null).await;
    assert_eq!(none.error_code().as_deref(), Some("internal_error"));
}

/// A key change that comes while other operations wait for the repository, or between two
/// phases of a backup: each opens it with the key it has when its turn comes.
#[tokio::test]
async fn operations_use_the_key_of_their_turn() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, repo, plan) = setup(dir.path()).await;
    let store = Arc::clone(&engine.store);
    let first = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await;
    assert_eq!(first.status(), SUCCESS, "{:?}", first.with_log());
    let snapshot = first.row().summary.unwrap()["snapshot_id"].clone();
    let root = dir.path().join("restore").to_string_lossy().into_owned();
    let docs = dir.path().join("data/docs").to_string_lossy().into_owned();
    // The change waits for the repository, and the others behind it, with what they read before.
    let held = engine.repo_lock(&repo).write_owned().await;
    let (changing, id) = (Arc::clone(&engine), repo.clone());
    let change = tokio::spawn(async move { keys::change_repo(&changing, &id, false, Some("second-key-123")).await });
    while engine.active_count() == 0 {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    tokio::time::sleep(Duration::from_millis(50)).await;
    let mut waiting = Vec::new();
    for (kind, params) in [
        (STATS, Value::Null),
        (CHECK, Value::Null),
        (PRUNE, Value::Null),
        (UNLOCK, Value::Null),
        (VERIFY, Value::Null),
        (RECOVERY, Value::Null),
        (ADOPT, Value::Null),
        (COMMAND, json!({"args": ["snapshots"]})),
        (PIN, json!({"snapshot": snapshot, "pinned": true})),
        (
            RESTORE,
            json!({"snapshot": "latest", "paths": [docs], "root": root, "name": "r1"}),
        ),
    ] {
        waiting.push(engine.submit(kind, &repo, None, "manual", params).await.unwrap());
    }
    for kind in [FORGET, BACKUP] {
        waiting.push(engine.submit(kind, &repo, Some(&plan), "manual", Value::Null).await.unwrap());
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    drop(held);
    let report = change.await.unwrap().unwrap();
    assert_eq!(report["repos"][0], json!({"repo": repo, "ok": true, "code": ""}));
    for op in waiting {
        op.finished().await;
        assert_eq!(op.status(), SUCCESS, "{} {:?}", op.kind, op.with_log());
    }
    // A backup in its first hook, with a copy: the key of the copy changes before it goes on, and that of its
    // own repository, which it has already, does not.
    let hook = dir.path().join("hooks/wait.sh");
    std::fs::set_permissions(dir.path().join("hooks"), std::fs::Permissions::from_mode(0o755)).unwrap();
    let go = dir.path().join("go");
    program(
        &hook,
        &format!("#!/bin/sh\nwhile [ ! -e {} ]; do sleep 0.05; done\n", go.display()),
    );
    let mut document = serde_json::to_value(store.config().plan(&plan).unwrap()).unwrap();
    document["hooks"]["before"] = json!("wait.sh");
    document["replicas"] = json!([{"storage": document["storage"], "path": "copy"}]);
    let copy = store.save_plan(Some(&plan), &document).await.unwrap().replicas[0].id.clone();
    let target = store.target(store.config().repo(&copy).unwrap(), None).unwrap();
    let made = engine
        .restic
        .run(&target, &["init".into()], None, None, None, false, &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(made.exit_code, 0);
    let backup = engine
        .submit(BACKUP, &repo, Some(&plan), "manual", Value::Null)
        .await
        .unwrap();
    while backup.public()["progress"]["phase"] != "before_hook" {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    for (id, changes) in [(&copy, true), (&repo, false)] {
        let report = keys::change_repo(&engine, id, false, Some("third-key-1234")).await.unwrap();
        assert_eq!(report["repos"][0]["ok"], changes, "{report}");
    }
    std::fs::write(&go, "").unwrap();
    backup.finished().await;
    assert_eq!(backup.status(), SUCCESS, "{:?}", backup.with_log());
    assert_eq!(backup.row().summary.unwrap()["replicas"][0]["ok"], true);
}

/// A key change does not wait behind a long operation: it fails, and nothing changes later.
#[tokio::test]
async fn a_busy_repository_keeps_its_key() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, repo, _) = setup(dir.path()).await;
    let held = engine.repo_lock(&repo).read_owned().await;
    let report = keys::change_repo(&engine, &repo, false, None).await.unwrap();
    assert_eq!(
        report,
        json!({"repos": [{"repo": repo, "ok": false, "code": "repo_not_free"}], "generated": true})
    );
    drop(held);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(engine.active_count(), 0);
    assert!(key_opens(&engine, &repo, "global-key-123").await);
    assert_eq!(engine.store.vault().repo_password(&repo), "");
}

/// A key that cannot be saved, in secrets.json or in config.json, does not stay in the
/// repository: the old one is in force, inside it and in the vault.
#[tokio::test]
async fn a_key_that_cannot_be_saved_is_taken_back() {
    for file in ["secrets.json", "config.json"] {
        let dir = tempfile::tempdir().unwrap();
        let (engine, repo, _) = setup(dir.path()).await;
        // A folder in the place of the file: no file can be renamed over it, not even by root.
        std::fs::remove_file(dir.path().join(file)).unwrap();
        std::fs::create_dir(dir.path().join(file)).unwrap();
        let new = json!({"new": "brand-new-key-1", "own": true});
        let op = run(&engine, KEY, &repo, None, new).await;
        assert_eq!(op.error_code().as_deref(), Some("save_failed"), "{file} {:?}", op.with_log());
        assert!(key_opens(&engine, &repo, "global-key-123").await, "{file}");
        assert!(!key_opens(&engine, &repo, "brand-new-key-1").await, "{file}");
        assert_eq!(engine.store.key_now(&repo).as_deref(), Some("global-key-123"), "{file}");
    }
}

/// The old key is taken away until it opens nothing, even when it is there twice; one that
/// cannot be removed is a warning: the new key is in force, and the old one opens it still.
#[tokio::test]
async fn an_old_key_goes_or_is_told() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, repo, _) = setup(dir.path()).await;
    let store = Arc::clone(&engine.store);
    let target = store.target(store.config().repo(&repo).unwrap(), None).unwrap();
    let again = dir.path().join("again");
    std::fs::write(&again, "global-key-123").unwrap();
    let args = [
        "key".to_string(),
        "add".into(),
        format!("--new-password-file={}", again.display()),
    ];
    let added = engine
        .restic
        .run(&target, &args, None, None, None, false, &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(added.exit_code, 0);
    let op = run(&engine, KEY, &repo, None, json!({"new": "second-key-123", "own": true})).await;
    assert_eq!(op.status(), SUCCESS, "{:?}", op.with_log());
    assert!(!key_opens(&engine, &repo, "global-key-123").await);
    // The storage refuses the removal: known before it is asked, or by its answer.
    std::fs::write(dir.path().join("rest-keys-stay"), "").unwrap();
    let report = keys::change_repo(&engine, &repo, false, Some("third-key-1234"))
        .await
        .unwrap();
    assert_eq!(report["repos"][0], json!({"repo": repo, "ok": true, "code": "key_old_kept"}));
    std::fs::remove_file(dir.path().join("rest-keys-stay")).unwrap();
    store.edit_config(|config| {
        for storage in &mut config.storages {
            storage.append_only = true;
        }
    });
    let op = run(&engine, KEY, &repo, None, json!({"new": "fourth-key-123", "own": true})).await;
    assert_eq!(
        (op.status().as_str(), op.error_code().as_deref()),
        (WARNING, Some("key_old_kept"))
    );
    assert!(
        op.with_log()["log"].to_string().contains("refuses deletions"),
        "{:?}",
        op.with_log()
    );
    for key in ["second-key-123", "third-key-1234", "fourth-key-123"] {
        assert!(key_opens(&engine, &repo, key).await, "{key}");
    }
    assert_eq!(store.vault().repo_password(&repo), "fourth-key-123");
}

/// The recovery key that is kept is the one of the repository that there is: of a plan moved to another
/// storage, of a copy, and of a repository made again where it was lost. The kit had that of the one
/// before, which opens nothing. A backup has it tried once, and one that opens is left as it is.
#[tokio::test]
async fn a_recovery_key_is_of_the_repository_that_there_is() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, _, _) = setup(dir.path()).await;
    let store = Arc::clone(&engine.store);
    let near = store.config().storages[0].id.clone();
    let far = local_storage(&store, dir.path(), "far").await;
    let extra = json!({"replicas": [{"storage": far, "path": "copy"}], "retries": 0});
    let plan = plan_on(&store, dir.path(), &near, "kept", extra).await;
    let copy = plan.replicas[0].id.clone();
    let make = async |repo: &str| {
        let target = store.target(store.config().repo(repo).unwrap(), None).unwrap();
        let (init, never) = (["init".to_string()], CancellationToken::new());
        let made = engine.restic.run(&target, &init, None, None, None, false, &never).await;
        assert_eq!(made.unwrap().exit_code, 0);
    };
    let kept = |repo: &str| store.vault().recovery_key(repo).to_string();
    let asked = || {
        let filter = Filter {
            kind: Some(RECOVERY.into()),
            ..Filter::default()
        };
        engine.history.list(&filter, None, 100).unwrap()
    };
    let backup = async || {
        let op = run(&engine, BACKUP, &plan.id, Some(&plan.id), Value::Null).await;
        assert_eq!(op.status(), SUCCESS, "{:?}", op.with_log());
        while engine.active_count() > 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    for repo in [&plan.id, &copy] {
        make(repo).await;
        assert_eq!(run(&engine, RECOVERY, repo, None, Value::Null).await.status(), SUCCESS);
        assert!(key_opens(&engine, repo, &kept(repo)).await);
    }
    let (main_key, copy_key) = (kept(&plan.id), kept(&copy));
    backup().await;
    assert_eq!(asked().len(), 2, "both were seen to open them");
    // An update from a version that did not look: tried once, and left.
    engine.history.delete_meta_prefix(recovery::OPENS).unwrap();
    backup().await;
    let tried = asked();
    assert_eq!(tried.len(), 4);
    for op in &tried[..2] {
        assert_eq!((op.row.status.as_str(), op.row.trigger.as_str()), (SUCCESS, "auto"));
        assert_eq!(op.row.summary.as_ref().unwrap()["added"], false);
    }
    assert_eq!((kept(&plan.id), kept(&copy)), (main_key.clone(), copy_key.clone()));
    // The plan and its copy change places with folders where there is another repository.
    let mut document = serde_json::to_value(store.config().plan(&plan.id).unwrap()).unwrap();
    document["path"] = json!("elsewhere");
    document["replicas"][0]["path"] = json!("copy-elsewhere");
    store.save_plan(Some(&plan.id), &document).await.unwrap();
    engine.accept_stands(&plan.id).await;
    for repo in [&plan.id, &copy] {
        make(repo).await;
        assert!(!key_opens(&engine, repo, &kept(repo)).await, "it is of the one before");
    }
    backup().await;
    let made = asked();
    assert_eq!(made.len(), 6);
    assert!(made[..2].iter().all(|op| op.row.summary.as_ref().unwrap()["added"] == true));
    for (repo, before) in [(&plan.id, &main_key), (&copy, &copy_key)] {
        assert_ne!(&kept(repo), before);
        assert!(key_opens(&engine, repo, &kept(repo)).await);
    }
    backup().await;
    assert_eq!(asked().len(), 6, "each is tried once");
    // Lost, and made again in the same place: who makes it asks at once.
    let main_key = kept(&plan.id);
    let folder = store.config().repo(&plan.id).unwrap().url.clone();
    std::fs::remove_dir_all(&folder).unwrap();
    make(&plan.id).await;
    let op = run(&engine, RECOVERY, &plan.id, None, Value::Null).await;
    assert_eq!(op.row().summary.unwrap()["added"], true);
    assert_ne!(kept(&plan.id), main_key);
    assert!(key_opens(&engine, &plan.id, &kept(&plan.id)).await);
    // One that nobody can try is not taken for a wrong one: the storage does not answer.
    let main_key = kept(&plan.id);
    let says = dir.path().join("says-cat");
    std::fs::write(&says, "Fatal: unable to open config file: dial tcp: connection refused").unwrap();
    assert_eq!(run(&engine, RECOVERY, &plan.id, None, Value::Null).await.status(), FAILED);
    assert_eq!(kept(&plan.id), main_key);
    std::fs::remove_file(says).unwrap();
    // One without, as a repository that was imported, gets it after a backup.
    store.set_recovery_key(&plan.id, "").await.unwrap();
    let before = asked().len();
    backup().await;
    assert_eq!(asked().len(), before + 1);
    assert!(key_opens(&engine, &plan.id, &kept(&plan.id)).await);
}

/// A repository whose key the vault lost is opened with its recovery key, and gets the new
/// one; without a recovery key nothing changes. The recovery key itself is never taken away.
#[tokio::test]
async fn a_lost_key_is_replaced_through_the_recovery_key() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, repo, _) = setup(dir.path()).await;
    let store = Arc::clone(&engine.store);
    let lose = "not-the-key-000";
    store.set_repo_key(&repo, Some(lose)).await.unwrap();
    let new = json!({"new": "brand-new-key-1", "own": true});
    let op = run(&engine, KEY, &repo, None, new.clone()).await;
    assert_eq!(op.error_code().as_deref(), Some("repo_wrong_password"));
    assert_eq!(store.vault().repo_password(&repo), lose);
    // With a recovery key, made while the key was right.
    store.set_repo_key(&repo, Some("global-key-123")).await.unwrap();
    assert_eq!(run(&engine, RECOVERY, &repo, None, Value::Null).await.status(), SUCCESS);
    let recovery = store.vault().recovery_key(&repo).to_string();
    assert!(key_opens(&engine, &repo, &recovery).await);
    store.set_repo_key(&repo, Some(lose)).await.unwrap();
    let op = run(&engine, KEY, &repo, None, new).await;
    assert_eq!(op.status(), SUCCESS, "{:?}", op.with_log());
    assert_eq!(store.vault().repo_password(&repo), "brand-new-key-1");
    assert!(key_opens(&engine, &repo, "brand-new-key-1").await);
    assert!(key_opens(&engine, &repo, &recovery).await, "the recovery key stays");
    // In force as the key too, it stays when that changes: the recovery kit says it opens it.
    let same = json!({"new": recovery, "own": true});
    assert_eq!(run(&engine, KEY, &repo, None, same).await.status(), SUCCESS);
    let op = run(&engine, KEY, &repo, None, json!({"new": "last-key-12345", "own": true})).await;
    assert_eq!(op.error_code().as_deref(), Some("key_old_kept"));
    assert!(key_opens(&engine, &repo, &recovery).await);
    assert!(key_opens(&engine, &repo, "last-key-12345").await);
    // On the global key, which opens it no longer: asked for again, it is not taken for good
    // unseen, and is put back in the repository.
    let (global, last) = {
        let vault = store.vault();
        (vault.global_password().to_string(), vault.repo_password(&repo).to_string())
    };
    store.set_repo_key(&repo, None).await.unwrap();
    take_key_out(&engine, &repo, &global, &last).await;
    assert!(!key_opens(&engine, &repo, "global-key-123").await);
    let report = keys::change_repo(&engine, &repo, true, None).await.unwrap();
    assert_eq!(report["repos"][0], json!({"repo": repo, "ok": true, "code": ""}));
    assert!(key_opens(&engine, &repo, "global-key-123").await);
    assert!(!store.config().repo(&repo).unwrap().own_key);
}

#[tokio::test]
async fn failures_hooks_and_replicas() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, repo, plan) = setup(dir.path()).await;
    let store = Arc::clone(&engine.store);
    // A replica that does not exist yet: the copy fails, the backup is a warning.
    let hooks = dir.path().join("hooks");
    std::fs::set_permissions(&hooks, std::fs::Permissions::from_mode(0o755)).unwrap();
    let script = hooks.join("note.sh");
    program(
        &script,
        &format!(
            "#!/bin/sh\necho \"$QUICKREST_EVENT $QUICKREST_STATUS\" >> {}\necho said $QUICKREST_EVENT\n",
            dir.path().join("hooks.log").display()
        ),
    );
    let failing = hooks.join("fail.sh");
    program(&failing, "#!/bin/sh\necho no >&2\nexit 4\n");
    let mut document = serde_json::to_value(store.config().plan(&plan).unwrap()).unwrap();
    document["replicas"] = json!([{"storage": store.config().repo(&plan).unwrap().storage, "path": "copy"}]);
    document["hooks"] = json!({"before": "note.sh", "after": "note.sh", "failure": "note.sh"});
    let saved = store.save_plan(Some(&plan), &document).await.unwrap();
    let replica = store.config().repo(&saved.replicas[0].id).unwrap().clone();
    let op = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await;
    assert_eq!(op.status(), WARNING, "{:?}", op.with_log());
    assert_eq!(op.error_code().as_deref(), Some("replica_failed"));
    // One that failed lacks this backup; one that is made has it.
    let copy = || {
        let plan = store.config().plan(&plan).unwrap().clone();
        crate::copies::told(&engine.history, &plan, history::now()).unwrap()[0].clone()
    };
    let first = copy();
    assert!(first["has"].is_null() && first["lacks"].is_number(), "{first}");
    assert_eq!(
        std::fs::read_to_string(dir.path().join("hooks.log")).unwrap(),
        "before running\nafter warning\n"
    );
    // Until its last hook ended it was under way, warning or not: who waits for it still does, and
    // another one is not refused after it was told as over.
    let (waits, go) = (hooks.join("waits.sh"), dir.path().join("go"));
    let script = format!(
        "#!/bin/sh\necho waiting\nfor _ in $(seq 400); do [ -e {} ] && break; sleep 0.05; done\n",
        go.display()
    );
    program(&waits, &script);
    document["hooks"] = json!({"after": "waits.sh"});
    store.save_plan(Some(&plan), &document).await.unwrap();
    let op = engine
        .submit(BACKUP, &repo, Some(&plan), "manual", Value::Null)
        .await
        .unwrap();
    while !op.with_log()["log"].to_string().contains("[waits.sh] waiting") {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(
        (op.status().as_str(), op.error_code().as_deref()),
        (RUNNING, Some("replica_failed"))
    );
    std::fs::write(&go, "").unwrap();
    op.finished().await;
    assert_eq!(op.status(), WARNING);
    // Now the replica exists: the copy works.
    let replica_target = store.target(&replica, None).unwrap();
    engine
        .restic
        .run(
            &replica_target,
            &["init".into()],
            None,
            None,
            None,
            false,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    let op = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await;
    assert_eq!(op.status(), SUCCESS, "{:?}", op.with_log());
    assert_eq!(op.row().summary.unwrap()["replicas"][0]["ok"], true);
    let now = copy();
    assert!(
        now["has"].as_f64() > first["lacks"].as_f64() && now["lacks"].is_null(),
        "{now} after {first}"
    );
    // A hook that writes a line too long to keep, then goes on: read to its end, on both its
    // streams, and none of them closed under it.
    let noisy = hooks.join("noisy.sh");
    let long = "head -c 70000 /dev/zero | tr '\\0' x";
    let script =
        format!("#!/bin/sh\nfor to in 1 2; do\n({long}; echo; sleep 0.2; echo after $to) >&$to\ndone\necho done >&2\n");
    program(&noisy, &script);
    document["hooks"] = json!({"before": "noisy.sh"});
    document["replicas"] = json!([]);
    store.save_plan(Some(&plan), &document).await.unwrap();
    let op = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await;
    assert_eq!(op.status(), SUCCESS, "{:?}", op.with_log());
    let said = op.with_log().to_string();
    for line in ["(line too long, skipped)", "after 1", "after 2", "done"] {
        assert!(said.contains(&format!("[noisy.sh] {line}")), "{line}: {said}");
    }
    // A hook that starts something and ends (a service started again): what it started goes on,
    // and the backup does not wait for it.
    let starts = hooks.join("starts.sh");
    let (alive, end) = (dir.path().join("alive"), dir.path().join("end"));
    // It goes on until the test says so, for two minutes at most.
    let script = format!(
        "#!/bin/sh\n(n=0; while [ ! -e {} ] && [ $n -lt 1200 ]; do n=$((n + 1)); sleep 0.1; done; echo yes > {}) &\necho started\n",
        end.display(),
        alive.display()
    );
    program(&starts, &script);
    document["hooks"] = json!({"before": "starts.sh"});
    store.save_plan(Some(&plan), &document).await.unwrap();
    let op = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await;
    assert_eq!(op.status(), SUCCESS, "{:?}", op.with_log());
    assert!(!alive.exists(), "not waited for");
    let said = op.with_log().to_string();
    assert!(
        said.contains("[starts.sh] started") && said.contains("goes on by itself"),
        "{said}"
    );
    std::fs::write(&end, "").unwrap();
    for _ in 0..600 {
        if alive.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(alive.exists(), "left alone");
    // A failing before hook stops the backup, and the failure hook runs.
    document["hooks"] = json!({"before": "fail.sh", "failure": "note.sh"});
    document["replicas"] = json!([]);
    store.save_plan(Some(&plan), &document).await.unwrap();
    let op = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await;
    assert_eq!(op.error_code().as_deref(), Some("hook_failed"));
    assert!(
        std::fs::read_to_string(dir.path().join("hooks.log"))
            .unwrap()
            .ends_with("failure running\n")
    );
    // A hook that became unsafe makes the plan invalid, as one that is not there any more: it is said in words.
    std::fs::set_permissions(&failing, std::fs::Permissions::from_mode(0o777)).unwrap();
    let told = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await.with_log();
    assert_eq!(told["error_code"], "plan_invalid");
    assert!(
        told["error"]
            .as_str()
            .unwrap()
            .starts_with("hooks.before: There is no fail.sh in the hooks folder"),
        "{told}"
    );
    // A plan and a repository that are gone.
    assert_eq!(
        run(&engine, BACKUP, &repo, Some("zzzz9999"), Value::Null)
            .await
            .error_code()
            .as_deref(),
        Some("plan_unknown")
    );
    assert_eq!(
        run(&engine, PRUNE, "zzzz9999", None, Value::Null)
            .await
            .error_code()
            .as_deref(),
        Some("repo_unknown")
    );
    assert_eq!(
        run(&engine, KEY, "zzzz9999", None, Value::Null).await.error_code().as_deref(),
        Some("repo_unknown")
    );
    assert_eq!(
        run(&engine, "other", &repo, None, Value::Null).await.error_code().as_deref(),
        Some("internal_error")
    );
}

/// The retention of a backup fails (a repository that lets nothing be removed): the backup is
/// told as failed, and its snapshot still gets its copy and the configuration.
#[tokio::test]
async fn a_retention_that_fails_does_not_stop_the_copies() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, repo, plan) = setup(dir.path()).await;
    let store = Arc::clone(&engine.store);
    let own = store.config().repo(&repo).unwrap().clone();
    let mut document = serde_json::to_value(store.config().plan(&plan).unwrap()).unwrap();
    document["replicas"] = json!([{"storage": own.storage, "path": "copy"}]);
    let saved = store.save_plan(Some(&plan), &document).await.unwrap();
    let copy = store.config().repo(&saved.replicas[0].id).unwrap().clone();
    let target = store.target(&copy, None).unwrap();
    let never = CancellationToken::new();
    let init = engine
        .restic
        .run(&target, &["init".into()], None, None, None, false, &never)
        .await;
    assert_eq!(init.unwrap().exit_code, 0);
    std::fs::write(dir.path().join("forget-fails"), &own.url).unwrap();
    let op = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await;
    assert_eq!(op.status(), FAILED, "{:?}", op.with_log());
    let row = op.row();
    assert!(row.error.unwrap().contains("cannot remove the snapshot"));
    let summary = row.summary.unwrap();
    assert_eq!(summary["replicas"][0]["ok"], true, "{summary}");
    assert!(summary.get("forgot").is_none(), "{summary}");
    // The backup and, in each, the configuration.
    let copied = engine.restic.json(&target, &["snapshots"], &never).await.unwrap();
    assert_eq!(copied.as_array().unwrap().len(), 2, "{copied}");
    // One that works again: the backup too.
    std::fs::remove_file(dir.path().join("forget-fails")).unwrap();
    let op = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await;
    assert_eq!(op.status(), SUCCESS, "{:?}", op.with_log());
    assert!(op.row().summary.unwrap().get("forgot").is_some());
}

/// The events a backup's health check was told, in order: none can reach the address the
/// test gives it, and each that cannot is a line of the log.
fn pings(log: &[String]) -> Vec<String> {
    log.iter()
        .filter_map(|line| line.strip_prefix("Health check ping failed (")?.split_once(')'))
        .map(|(event, _)| event.to_string())
        .collect()
}

/// A plan's health check is told how each backup ends, however it ends: a hook that fails
/// after it and a backup that cannot start too. Only one stopped with the core is told
/// nothing: it goes on at the next start. And one that is ended to be made again, as when it gives way to a
/// restore.
#[tokio::test]
async fn a_health_check_is_told_how_each_backup_ends() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, repo, plan) = setup(dir.path()).await;
    let store = Arc::clone(&engine.store);
    let hooks = dir.path().join("hooks");
    std::fs::set_permissions(&hooks, std::fs::Permissions::from_mode(0o755)).unwrap();
    let hold = dir.path().join("hold");
    for (name, text) in [
        ("fail.sh", "exit 4".to_string()),
        ("wait.sh", format!("while [ -e {} ]; do sleep 0.05; done", hold.display())),
    ] {
        program(&hooks.join(name), &format!("#!/bin/sh\n{text}\n"));
    }
    let base = {
        let mut document = serde_json::to_value(store.config().plan(&plan).unwrap()).unwrap();
        // Nothing listens there: a connection to it is refused at once by the system.
        document["healthcheck_url"] = json!("http://255.255.255.255/ping");
        document
    };
    let with = |changes: Value| {
        let mut document = base.clone();
        for (key, value) in changes.as_object().unwrap() {
            document[key] = value.clone();
        }
        document
    };
    let copy = json!([{"storage": store.config().repo(&plan).unwrap().storage, "path": "copy"}]);
    for (changes, code, told) in [
        (json!({}), None, vec!["start", "success"]),
        // A copy whose repository is not there: a warning.
        (json!({"replicas": copy}), Some("replica_failed"), vec!["start", "fail"]),
        (
            json!({"hooks": {"before": "fail.sh"}}),
            Some("hook_failed"),
            vec!["start", "fail"],
        ),
        (
            json!({"hooks": {"after": "fail.sh"}}),
            Some("hook_failed"),
            vec!["start", "fail"],
        ),
    ] {
        store.save_plan(Some(&plan), &with(changes)).await.unwrap();
        let op = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await;
        assert_eq!(op.error_code().as_deref(), code, "{:?}", op.with_log());
        let log: Vec<String> = lock(&op.state).log.iter().cloned().collect();
        assert_eq!(pings(&log), told, "{code:?}: {log:?}");
    }
    // A hook that anyone may change now: the plan is refused before anything runs.
    std::fs::set_permissions(hooks.join("fail.sh"), std::fs::Permissions::from_mode(0o777)).unwrap();
    let op = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await;
    assert_eq!(op.error_code().as_deref(), Some("plan_invalid"));
    let log: Vec<String> = lock(&op.state).log.iter().cloned().collect();
    assert_eq!(pings(&log), ["fail"], "{log:?}");
    // Cancelled while it runs, then stopped with the core.
    std::fs::write(&hold, "").unwrap();
    store
        .save_plan(Some(&plan), &with(json!({"hooks": {"before": "wait.sh"}})))
        .await
        .unwrap();
    for (by, told) in [
        ("hand", vec!["start", "fail"]),
        ("itself", vec!["start"]),
        ("stop", vec!["start"]),
    ] {
        let op = engine
            .submit(BACKUP, &repo, Some(&plan), "manual", Value::Null)
            .await
            .unwrap();
        while op.public()["progress"]["phase"] != "before_hook" {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        match by {
            "hand" => assert!(engine.cancel(op.id).await),
            "itself" => assert_eq!(engine.end_those(&|one| one.id == op.id, "for a test").await, ["manual"]),
            _ => engine.stop().await,
        }
        let log = engine.history.get(op.id).unwrap().unwrap().log.unwrap();
        assert_eq!(pings(&log), told, "{log:?}");
    }
}

#[tokio::test]
async fn a_hold_stops_new_operations() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, repo, plan) = setup(dir.path()).await;
    let hold = engine.hold().await.expect("nothing runs");
    assert!(engine.is_held());
    assert!(engine.hold().await.is_none(), "one hold at a time");
    assert!(matches!(
        engine.submit(BACKUP, &repo, Some(&plan), "schedule", Value::Null).await,
        Err(SubmitError::Held)
    ));
    drop(hold);
    assert!(!engine.is_held());
    let op = engine
        .submit(BACKUP, &repo, Some(&plan), "schedule", json!({"delay": 600}))
        .await
        .unwrap();
    assert!(engine.hold().await.is_none(), "an operation is queued");
    assert!(engine.cancel(op.id).await);
    assert!(engine.hold().await.is_some());
    engine.stop().await;
}

/// A backup that waits for its next try, or for its random delay, ends when somebody asks for a backup of the
/// plan, and that one begins at once, with the plan as it is now: what was wrong was put right. Its schedule
/// does not hurry it; nor is one that goes on ended.
#[tokio::test]
async fn asked_for_by_hand_a_backup_waits_no_more() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, repo, plan) = setup(dir.path()).await;
    let says = dir.path().join("says-backup");
    let ask = async |trigger: &str, params: Value| engine.submit(BACKUP, &repo, Some(&plan), trigger, params).await;
    let waits = async |op: &Operation, what: &str| {
        while !op.public()["progress"][what].is_number() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    let asked = async |old: Arc<Operation>| {
        assert!(matches!(ask("schedule", Value::Null).await, Err(SubmitError::Duplicate(_))));
        let new = ask("manual", Value::Null).await.ok().unwrap();
        assert_eq!((old.status(), old.id == new.id), (CANCELLED.to_string(), false));
        assert!(old.with_log()["log"].to_string().contains("Stopped: asked for again"));
        new.finished().await;
        assert_eq!(new.status(), SUCCESS, "{:?}", new.with_log());
    };
    std::fs::write(&says, "Fatal: the server is on fire").unwrap();
    let op = ask("schedule", Value::Null).await.ok().unwrap();
    waits(&op, "retry_at").await;
    std::fs::remove_file(&says).unwrap();
    let mut document = serde_json::to_value(engine.store.config().plan(&plan).unwrap()).unwrap();
    document["tags"] = json!(["put-right"]);
    engine.store.save_plan(Some(&plan), &document).await.unwrap();
    asked(op).await;
    let target = engine.store.target(engine.store.config().repo(&repo).unwrap(), None).unwrap();
    let arguments = ["snapshots", "--tag=put-right"];
    let made = engine
        .restic
        .json(&target, &arguments, &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(made.as_array().unwrap().len(), 1);
    let op = ask("schedule", json!({"delay": 600})).await.ok().unwrap();
    waits(&op, "starts_at").await;
    // That of another plan goes on waiting.
    let disk = engine.store.config().storages[0].id.clone();
    let other = plan_on(&engine.store, dir.path(), &disk, "other", json!({})).await.id;
    let late = json!({"delay": 600});
    let far = engine.submit(BACKUP, &other, Some(&other), "schedule", late).await.unwrap();
    waits(&far, "starts_at").await;
    asked(op).await;
    assert_eq!(far.status(), QUEUED);
    assert!(engine.cancel(far.id).await);
    let held = engine.repo_lock(&repo).write_owned().await;
    let op = ask("schedule", Value::Null).await.ok().unwrap();
    assert!(matches!(ask("manual", Value::Null).await, Err(SubmitError::Duplicate(_))));
    drop(held);
    op.finished().await;
    assert_eq!(op.status(), SUCCESS, "{:?}", op.with_log());
}

#[tokio::test]
async fn retries_and_cancels() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, repo, plan) = setup(dir.path()).await;
    let store = Arc::clone(&engine.store);
    let mut document = serde_json::to_value(store.config().plan(&plan).unwrap()).unwrap();
    document["retries"] = json!(1);
    document["retry_delay"] = json!(1);
    store.save_plan(Some(&plan), &document).await.unwrap();
    // No folder is there: a failure that names them, tried again, as a disk may come back.
    std::fs::remove_dir_all(dir.path().join("data")).unwrap();
    let op = engine
        .submit(BACKUP, &repo, Some(&plan), "manual", Value::Null)
        .await
        .unwrap();
    let missing = format!("Missing: {}", dir.path().join("data").display());
    let again = format!("Failed ({missing}); trying again in 1 min");
    for _ in 0..500 {
        if op.with_log()["log"].to_string().contains(&again) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(op.with_log()["log"].to_string().contains(&again), "{}", op.with_log());
    assert!(engine.cancel(op.id).await);
    op.finished().await;
    document["retries"] = json!(0);
    store.save_plan(Some(&plan), &document).await.unwrap();
    let op = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await;
    assert_eq!(op.error_code().as_deref(), Some("paths_missing"));
    assert_eq!(op.with_log()["error"], missing);
    document["retries"] = json!(1);
    store.save_plan(Some(&plan), &document).await.unwrap();
    std::fs::create_dir_all(dir.path().join("data")).unwrap();
    // A failing restic is retried after a minute: cancel it while it waits.
    let locked = engine.repo_lock(&repo);
    let held = locked.write_owned().await;
    let op = engine
        .submit(BACKUP, &repo, Some(&plan), "manual", Value::Null)
        .await
        .unwrap();
    assert!(matches!(
        engine.submit(BACKUP, &repo, Some(&plan), "manual", Value::Null).await,
        Err(SubmitError::Duplicate(_))
    ));
    assert_eq!(engine.status("").len(), 1);
    assert_eq!(engine.active_count(), 1);
    assert!(engine.active(op.id).is_some());
    assert!(engine.cancel(op.id).await);
    drop(held);
    assert_eq!(op.status(), CANCELLED);
    assert!(!engine.cancel(op.id).await);
    // Two of the same asked at the same instant (two clicks, a schedule and a click): one is
    // queued, the other is told of it.
    let held = engine.repo_lock(&repo).write_owned().await;
    let (first, second) = tokio::join!(
        engine.submit(BACKUP, &repo, Some(&plan), "manual", Value::Null),
        engine.submit(BACKUP, &repo, Some(&plan), "schedule", Value::Null)
    );
    let op = first.unwrap();
    assert!(matches!(second, Err(SubmitError::Duplicate(found)) if found["id"] == op.id));
    assert_eq!(engine.active_count(), 1);
    assert!(engine.cancel(op.id).await);
    drop(held);
    // A random start delay: queued, with when it starts, until a cancel.
    let op = engine
        .submit(BACKUP, &repo, Some(&plan), "schedule", json!({"delay": 600}))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(op.status(), QUEUED);
    assert!(op.public()["progress"]["starts_at"].as_f64().unwrap() > history::now() + 500.0);
    assert!(engine.cancel(op.id).await);
    assert_eq!(op.status(), CANCELLED);
    let op = run(&engine, UNLOCK, &repo, None, json!({"delay": 1})).await;
    assert_eq!(op.status(), SUCCESS);
    assert!(op.with_log()["log"][0].as_str().unwrap().contains("random delay"));
    // A wrong key is not retried.
    store.set_global_key("not-the-key-000").await.unwrap();
    let op = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await;
    assert_eq!(op.error_code().as_deref(), Some("repo_wrong_password"));
    assert_eq!(engine.store.tested("repo", &repo)["state"], "failed");
    engine.resize();
    engine.stop().await;
    assert!(matches!(
        engine.submit(PRUNE, &repo, None, "manual", Value::Null).await,
        Err(SubmitError::ShuttingDown)
    ));
}

/// A power cut during an operation leaves restic's lock in the repository. The next backups
/// take it away by themselves once it is surely of a run that is no more, and say so; until
/// then the backup fails, and the lock stays.
#[tokio::test]
async fn a_backup_gets_past_a_lock_left_by_a_power_cut() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, repo, plan) = setup(dir.path()).await;
    let mut document = serde_json::to_value(engine.store.config().plan(&plan).unwrap()).unwrap();
    document["retries"] = json!(0);
    engine.store.save_plan(Some(&plan), &document).await.unwrap();
    let at = std::path::PathBuf::from(
        &engine
            .store
            .target(engine.store.config().repo(&repo).unwrap(), None)
            .unwrap()
            .url,
    );
    let young = leave_lock(&at, 'a', 10);
    let op = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await;
    assert_eq!(op.error_code().as_deref(), Some("repo_locked"), "{:?}", op.with_log());
    assert!(young.exists());
    let old = leave_lock(&at, 'a', 45);
    let op = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await;
    assert_eq!(op.status(), SUCCESS, "{:?}", op.with_log());
    assert!(!old.exists());
    let log = op.with_log()["log"].to_string();
    assert!(log.contains("The lock was left by a run that did not end"), "{log}");
}

/// An operation waiting for its repository holds no place of the storage: with one place
/// only, another plan's backup runs while the first waits behind what holds its repository.
#[tokio::test]
async fn waiting_for_a_repository_holds_no_place() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, repo, plan) = setup(dir.path()).await;
    let store = Arc::clone(&engine.store);
    let disk = store.config().repo(&plan).unwrap().storage.clone();
    let mut document = serde_json::to_value(store.config().storage(&disk).unwrap()).unwrap();
    document["max_concurrent"] = json!(1);
    store.save_storage(Some(&disk), &document).await.unwrap();
    let other = plan_on(&store, dir.path(), &disk, "other", json!({"name": "Other"})).await;
    let other_repo = store.config().repo(&other.id).unwrap().clone();
    let init = engine
        .restic
        .run(
            &store.target(&other_repo, None).unwrap(),
            &["init".into()],
            None,
            None,
            None,
            false,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(init.exit_code, 0);
    // The first plan's repository is held alone, as a long prune holds it.
    let held = engine.repo_lock(&repo).write_owned().await;
    let waiting = engine
        .submit(BACKUP, &repo, Some(&plan), "manual", Value::Null)
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(waiting.status(), QUEUED);
    // The storage's one place is free for the other plan, and for a check of its repository.
    for kind in [BACKUP, CHECK] {
        let plan = (kind == BACKUP).then_some(other.id.as_str());
        let ran = tokio::time::timeout(Duration::from_secs(30), run(&engine, kind, &other_repo.id, plan, Value::Null))
            .await
            .expect("the place was held by the backup that waits for its repository");
        assert_eq!(ran.status(), SUCCESS, "{kind}: {:?}", ran.error_code());
    }
    assert_eq!(waiting.status(), QUEUED);
    // Its repository free again, the one that waited runs.
    drop(held);
    tokio::time::timeout(Duration::from_secs(30), waiting.finished())
        .await
        .expect("the backup that waited never ran");
    assert_eq!(waiting.status(), SUCCESS, "{:?}", waiting.error_code());
    // And the other way: a place waited for holds no repository. The place taken, a backup
    // waits for it; its repository can still be held alone meanwhile.
    let place = engine.slot(BACKUP, &[&disk], &CancellationToken::new()).await.unwrap();
    let waiting = engine
        .submit(BACKUP, &repo, Some(&plan), "manual", Value::Null)
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(waiting.status(), QUEUED);
    assert!(
        engine.repo_lock(&repo).try_write_owned().is_ok(),
        "a repository held while waiting for a place"
    );
    drop(place);
    tokio::time::timeout(Duration::from_secs(30), waiting.finished())
        .await
        .expect("the backup that waited for a place never ran");
    assert_eq!(waiting.status(), SUCCESS, "{:?}", waiting.error_code());
    engine.stop().await;
}

/// A plan kept forever refuses its retention run by hand: the counts it keeps for a
/// change of mind are never applied.
#[tokio::test]
async fn a_plan_kept_forever_is_never_forgotten() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, _, _) = setup(dir.path()).await;
    let disk = engine.store.config().storages[0].id.clone();
    let extra = json!({"forget": false, "retention": {"keep_last": 1, "keep_daily": 0, "keep_weekly": 0, "keep_monthly": 0}});
    let plan = plan_on(&engine.store, dir.path(), &disk, "forever", extra).await;
    let op = run(&engine, FORGET, &plan.id, Some(&plan.id), Value::Null).await;
    assert_eq!(op.error_code().as_deref(), Some("retention_forever"));
}

#[tokio::test]
async fn protected_snapshots_are_never_forgotten() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, repo, plan) = setup(dir.path()).await;
    let protected = Engine::new(
        Arc::clone(&engine.store),
        Arc::clone(&engine.restic),
        LogBuffer::new(10, false),
        "h",
        dir.path().join("tmp"),
        true,
    );
    let op = run(&protected, FORGET, &repo, Some(&plan), Value::Null).await;
    assert_eq!(op.error_code().as_deref(), Some("snapshots_protected"));
    let op = run(&protected, BACKUP, &repo, Some(&plan), Value::Null).await;
    assert_eq!(op.status(), SUCCESS);
    assert!(op.row().summary.unwrap().get("forgot").is_none());
    // Nor by hand in the console; reading is fine.
    let tag = json!({"args": ["tag", "--add", "x", "latest"]});
    let op = run(&protected, COMMAND, &repo, Some(&plan), tag).await;
    assert_eq!(op.error_code().as_deref(), Some("snapshots_protected"));
    let op = run(&protected, COMMAND, &repo, Some(&plan), json!({"args": ["snapshots"]})).await;
    assert_eq!(op.status(), SUCCESS);
}

/// An engine with a plan of a folder, srv in dir, that holds its own repository in backups/own; and the commands
/// that restic was given.
async fn plan_over_its_repository(dir: &std::path::Path) -> (Arc<Engine>, String, Arc<Mutex<Vec<String>>>) {
    let srv = dir.join("srv");
    std::fs::create_dir_all(srv.join("docs")).unwrap();
    std::fs::create_dir_all(srv.join("backups")).unwrap();
    std::fs::write(srv.join("docs/a.txt"), "first").unwrap();
    let whole = vec![srv.to_string_lossy().into_owned()];
    let roots = crate::config::Roots {
        backup: whole.clone(),
        restore: vec![dir.to_string_lossy().into_owned()],
        inplace: whole.clone(),
        repo: whole.clone(),
    };
    let store = Arc::new(crate::store::tests::store_with(dir, roots));
    store.set_global_key("global-key-123").await.unwrap();
    let disk = json!({"name": "disk", "kind": "local", "location": srv.join("backups").to_string_lossy()});
    let disk = store.save_storage(None, &disk).await.unwrap().id;
    let extra = json!({"paths": whole, "forget": false, "retries": 0});
    let plan = plan_on(&store, dir, &disk, "own", extra).await.id;
    let (restic, commands) = fake_restic(dir);
    let logs = LogBuffer::new(1000, false);
    let engine = Engine::new(Arc::clone(&store), Arc::new(restic), logs, "h", dir.join("tmp"), false);
    let (made, never) = (["init".to_string()], CancellationToken::new());
    let target = store.target(store.config().repo(&plan).unwrap(), None).unwrap();
    let ran = engine.restic.run(&target, &made, None, None, None, false, &never).await;
    assert_eq!(ran.unwrap().exit_code, 0);
    (engine, plan, commands)
}

/// The first backup of a version that leaves out the plan's own repository, and what the system makes up in its folder,
/// after one of a version that took them: there are far fewer files, and none is missing. Those that are missing are
/// told all the same.
#[tokio::test]
async fn a_backup_without_its_own_repository_lacks_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, plan, commands) = plan_over_its_repository(dir.path()).await;
    let paths = crate::disks::tests::paths_in(dir.path());
    let (docs, packs) = (dir.path().join("srv/docs"), dir.path().join("srv/backups/own/packs"));
    let made_up = dir.path().join("srv/proc");
    let line = format!("30 1 0:5 / {} rw - proc proc rw\n", made_up.display());
    std::fs::write(&paths.mountinfo, line).unwrap();
    engine.set_disks(Arc::new(crate::disks::Watch::new(paths)));
    std::fs::create_dir(&packs).unwrap();
    std::fs::create_dir(&made_up).unwrap();
    let fill = |folder: &std::path::Path, files: std::ops::Range<usize>| {
        for n in files {
            std::fs::write(folder.join(format!("f{n}")), "x").unwrap();
        }
    };
    fill(&packs, 0..40);
    fill(&made_up, 0..70);
    fill(&docs, 0..11);
    let backup = async || run(&engine, BACKUP, &plan, Some(&plan), Value::Null).await.with_log();
    let told = backup().await;
    assert_eq!(told["status"], SUCCESS, "{told}");
    assert!(told["summary"]["total_files_processed"].as_u64().unwrap() > 120, "{told}");
    let said = format!("Left out, made up by the system: {}\"", made_up.display());
    assert!(told["log"].to_string().contains(&said), "{told}");
    let given = commands.lock().unwrap().join("\n");
    assert!(given.contains(&format!(" --exclude={}/* ", made_up.display())), "{given}");
    // From here on it is left out, by a version that remembers what it finds: nothing is, as yet.
    std::fs::write(dir.path().join("leaves-out"), "").unwrap();
    let updated = || engine.history.delete_meta(&format!("stood:{plan}")).unwrap();
    updated();
    for n in 0..9 {
        std::fs::remove_file(docs.join(format!("f{n}"))).unwrap();
    }
    let told = backup().await;
    let words = "there are 3 files where there were 12 in the last backup that the repository has";
    assert_eq!((&told["status"], &told["error"]), (&json!(WARNING), &json!(words)), "{told}");
    // The snapshot of this one goes, and it is the first again.
    let repo = dir.path().join("srv/backups/own/repo.json");
    let mut kept: Value = serde_json::from_str(&std::fs::read_to_string(&repo).unwrap()).unwrap();
    kept["snapshots"].as_array_mut().unwrap().truncate(1);
    std::fs::write(&repo, kept.to_string()).unwrap();
    updated();
    fill(&docs, 0..11);
    let told = backup().await;
    assert_eq!((&told["status"], &told["error"]), (&json!(SUCCESS), &Value::Null), "{told}");
    assert_eq!(told["summary"]["total_files_processed"], 12, "{told}");
}

/// A container that was given the folder of its repositories, and the home of who keeps it there, sees it twice: a
/// plan of that home leaves its own repository out there too, or each backup would hold what the one before it wrote;
/// and the files prepared for download. No restore goes over them, nor over QuickRest's own state.
#[tokio::test]
async fn a_repository_that_is_seen_twice() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, repo, plan) = setup(dir.path()).await;
    let at = |name: &str| dir.path().join(name).to_string_lossy().into_owned();
    let home = at("data/docs");
    let mounted = [
        format!("30 1 8:1 /home/me/quickrest/config {} rw - ext4 /dev/sda1 rw\n", at("")),
        format!("31 1 8:1 /home/me/quickrest/repos {} rw - ext4 /dev/sda1 rw\n", at("repos")),
        format!("32 1 8:1 /home/me {home} rw - ext4 /dev/sda1 rw\n"),
    ];
    let paths = crate::disks::tests::paths_in(dir.path());
    std::fs::write(&paths.mountinfo, mounted.concat()).unwrap();
    engine.set_disks(Arc::new(crate::disks::Watch::new(paths)));
    engine.set_archives(Arc::new(crate::archives::Archives::new(dir.path().join("downloads"))));
    let told = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await.with_log();
    let again = format!("{home}/quickrest/repos/disk/main");
    let log = told["log"].to_string();
    assert!(
        log.contains(&format!("Left out, the repository of this plan: {again}\"")),
        "{told}"
    );
    let its = engine.store.config().plan(&plan).unwrap().clone();
    let downloads = format!("{home}/quickrest/config/downloads");
    let left_out = engine.downloads_in((&its).into()).await;
    assert_eq!(left_out, std::slice::from_ref(&downloads));
    let in_use = engine.in_use().await.unwrap();
    let state = format!("{home}/quickrest/config/secrets.json");
    for one in [
        again,
        at("repos/disk/main"),
        downloads,
        at("downloads"),
        state,
        at("secrets.json"),
    ] {
        assert!(in_use.contains(&one), "{one}: {in_use:?}");
    }
}

/// What the system makes up in the folders of a plan is told by the names that they have there, the outer ones first;
/// what the plan leaves out by itself is not told.
#[tokio::test]
async fn what_the_system_makes_up_in_a_plan() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, _, plan) = setup(dir.path()).await;
    let docs = dir.path().join("data/docs").to_string_lossy().into_owned();
    let link = dir.path().join("data/link").to_string_lossy().into_owned();
    std::os::unix::fs::symlink(&docs, &link).unwrap();
    let paths = crate::disks::tests::paths_in(dir.path());
    let line = |(place, kind): (&str, &str)| format!("30 1 0:5 / {docs}/{place} rw - {kind} {kind} rw\n");
    let mounted = [
        ("a/b/proc", "proc"),
        ("sys", "sysfs"),
        ("skip/proc", "proc"),
        ("run", "tmpfs"),
    ];
    std::fs::write(&paths.mountinfo, mounted.map(line).concat()).unwrap();
    engine.set_disks(Arc::new(crate::disks::Watch::new(paths)));
    let mut plan = engine.store.config().plan(&plan).unwrap().clone();
    plan.excludes = vec![format!("{link}/skip")];
    plan.paths = vec![link.clone()];
    let found = engine.made_up_in((&plan).into()).await;
    let found: Vec<String> = found.into_iter().map(|place| place.path).collect();
    assert_eq!(found, [format!("{link}/sys"), format!("{link}/a/b/proc")]);
    plan.source = "elsewhere".into();
    assert!(engine.made_up_in((&plan).into()).await.is_empty());
}

/// A plan of a folder that holds its own repository leaves it out, and no restore goes over it: not even
/// from the snapshots of before, which have it (the fake engine takes all, as every version did), and
/// not when the folder is rolled back, which deleted the snapshots made since.
#[tokio::test]
async fn the_repository_among_the_files_is_left_alone() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, plan, commands) = plan_over_its_repository(dir.path()).await;
    let srv = dir.path().join("srv");
    let whole = vec![srv.to_string_lossy().into_owned()];
    let at = |name: &str| srv.join(name).to_string_lossy().into_owned();
    let own = at("backups/own");
    let snapshots = || {
        let text = std::fs::read_to_string(format!("{own}/repo.json")).unwrap();
        let told: Value = serde_json::from_str(&text).unwrap();
        told["snapshots"].as_array().unwrap().clone()
    };
    let mut first = Value::Null;
    for text in ["first", "second", "third"] {
        std::fs::write(at("docs/a.txt"), text).unwrap();
        let told = run(&engine, BACKUP, &plan, Some(&plan), Value::Null).await.with_log();
        assert_eq!(told["status"], SUCCESS, "{told}");
        let said = format!("Left out, the repository of this plan: {own}");
        assert!(told["log"].to_string().contains(&said), "{told}");
        if first.is_null() {
            first = told["summary"]["snapshot_id"].clone();
        }
    }
    let excluded = format!("--exclude={own}");
    let backups = commands
        .lock()
        .unwrap()
        .iter()
        .filter(|line| line.contains("backup --json"))
        .cloned()
        .collect::<Vec<_>>();
    assert!(
        backups.len() == 3 && backups.iter().all(|line| line.contains(&excluded)),
        "{backups:?}"
    );
    let before = snapshots();
    for existing in ["rollback", "replace"] {
        std::fs::write(at("docs/a.txt"), "last").unwrap();
        std::fs::write(at("docs/new.txt"), "x").unwrap();
        let asked = json!({"snapshot": first, "paths": whole, "into": "in_place", "existing": existing});
        let told = run(&engine, RESTORE, &plan, None, asked).await.with_log();
        assert_eq!(told["status"], SUCCESS, "{told}");
        assert_eq!(std::fs::read_to_string(at("docs/a.txt")).unwrap(), "first", "{existing}");
        assert_eq!(srv.join("docs/new.txt").exists(), existing == "replace");
        assert_eq!(snapshots(), before, "{existing}: the repository is as it was");
        assert_eq!(told["summary"]["untouched"], json!([own]));
        assert!(
            told["log"]
                .to_string()
                .contains(&format!("Not touched, since QuickRest uses it: {own}"))
        );
    }
    let asked = json!({"snapshot": first, "paths": [format!("{own}/repo.json")], "into": "in_place", "existing": "replace"});
    let op = run(&engine, RESTORE, &plan, None, asked).await;
    assert_eq!(op.error_code().as_deref(), Some("restore_over_repository"));
    assert_eq!(snapshots(), before);
    // Nor over what QuickRest has open.
    let state = std::fs::canonicalize(dir.path()).unwrap();
    for name in [
        "config.json",
        "secrets.json",
        "history.db",
        "history.db-wal",
        "rclone.conf",
        "backups",
    ] {
        let path = state.join(name).to_string_lossy().into_owned();
        assert!(engine.in_use().await.unwrap().contains(&path), "{name}");
    }
}

/// A copy of a repository that lets nothing go takes the snapshots that its own retention keeps, those
/// that are pinned too, and not each night all those that it has forgotten. While the retention
/// waits, and in a plan that keeps everything, it takes them all.
#[tokio::test]
async fn a_copy_does_not_take_again_what_it_forgot() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, _, _) = setup(dir.path()).await;
    let store = Arc::clone(&engine.store);
    let near = store.config().storages[0].id.clone();
    let far = local_storage(&store, dir.path(), "far").await;
    let keep = json!({"keep_last": 2, "keep_daily": 0, "keep_weekly": 0, "keep_monthly": 0});
    let extra = json!({"retention": keep, "replicas": [{"storage": far, "path": "copy"}]});
    let plan = plan_on(&store, dir.path(), &near, "kept", extra).await;
    let copy = plan.replicas[0].id.clone();
    store.edit_config(|config| config.storages.iter_mut().find(|s| s.id == near).unwrap().append_only = true);
    let (made, never) = (["init".to_string()], CancellationToken::new());
    for repo in [&plan.id, &copy] {
        let target = store.target(store.config().repo(repo).unwrap(), None).unwrap();
        let outcome = engine.restic.run(&target, &made, None, None, None, false, &never).await;
        assert_eq!(outcome.unwrap().exit_code, 0);
    }
    let backup = async || {
        let told = run(&engine, BACKUP, &plan.id, Some(&plan.id), Value::Null).await.with_log();
        assert_eq!(told["status"], SUCCESS, "{told}");
        let count = |text: &str| {
            told["log"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|l| l.to_string().contains(text))
                .count()
        };
        count(" saved, copied from ")
    };
    let held = |repo: &str| {
        let folder = store.config().repo(repo).unwrap().url.clone();
        let text = std::fs::read_to_string(PathBuf::from(&folder).join("repo.json")).unwrap();
        let told: Value = serde_json::from_str(&text).unwrap();
        let plans = |snapshot: &&Value| snapshot["tags"].to_string().contains(&plan.tag());
        told["snapshots"]
            .as_array()
            .unwrap()
            .iter()
            .filter(plans)
            .cloned()
            .collect::<Vec<_>>()
    };
    for night in 1..=6 {
        assert_eq!(backup().await, 1, "night {night}: the new one alone");
        assert_eq!((held(&plan.id).len(), held(&copy).len()), (night, night.min(2)));
    }
    // An old one, pinned where it cannot be forgotten, goes to the copy and stays.
    let url = store.config().repo(&plan.id).unwrap().url.clone();
    let file = PathBuf::from(&url).join("repo.json");
    let mut told: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    let first = held(&plan.id)[0]["id"].clone();
    let snapshots = told["snapshots"].as_array_mut().unwrap();
    let pinned = snapshots.iter_mut().find(|snapshot| snapshot["id"] == first).unwrap();
    pinned["tags"].as_array_mut().unwrap().push(json!(crate::config::PIN_TAG));
    std::fs::write(&file, told.to_string()).unwrap();
    assert_eq!((backup().await, held(&copy).len()), (2, 3));
    assert_eq!((backup().await, held(&copy).len()), (1, 3));
    // Kept forever: every one of them.
    let mut document = serde_json::to_value(store.config().plan(&plan.id).unwrap()).unwrap();
    document["forget"] = json!(false);
    store.save_plan(Some(&plan.id), &document).await.unwrap();
    assert_eq!(backup().await, held(&plan.id).len() - 3);
    assert_eq!(held(&copy).len(), held(&plan.id).len());
}

/// With deletions that wait, one that is kept in the repository is kept in its copy too. Gone from there it would be copied
/// again by the next backup, to wait and to go once more, with a notification each time.
#[tokio::test]
async fn what_is_kept_is_kept_in_the_copy() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, repos, _) = plan_with_a_copy(dir.path()).await;
    let told = Arc::new(Mutex::new(0));
    let count = Arc::clone(&told);
    engine.set_on_delayed(Box::new(move |_, many, _, _| *count.lock().unwrap() += many));
    engine.force_delete_delay(1);
    let store = Arc::clone(&engine.store);
    let mut document = serde_json::to_value(store.config().plan(&repos[0]).unwrap()).unwrap();
    document["retention"] = json!({"keep_last": 1, "keep_daily": 0, "keep_weekly": 0, "keep_monthly": 0});
    store.save_plan(Some(&repos[0]), &document).await.unwrap();
    let backup = async || {
        let op = run(&engine, BACKUP, &repos[0], Some(&repos[0]), Value::Null).await;
        assert_eq!(op.status(), SUCCESS, "{:?}", op.with_log());
    };
    // The first waits in both; it is kept in the repository alone.
    backup().await;
    let waits = || engine.deletions.list();
    assert_eq!((waits().len(), *told.lock().unwrap()), (2, 2));
    let first = waits().into_iter().find(|one| one.repo == repos[0]).unwrap();
    engine.deletions.keep(&[first.id], "ann").await.unwrap();
    assert!(waits().iter().all(|one| one.kept_by == "ann"), "{:?}", waits());
    // It went from the copy all the same, as with a version before: copied there again, it stays.
    let there = waits().into_iter().find(|one| one.repo == repos[1]).unwrap().snapshot;
    let target = store.target(store.config().repo(&repos[1]).unwrap(), None).unwrap();
    let forget = ["forget".to_string(), "--".into(), there.clone()];
    let never = CancellationToken::new();
    engine
        .restic
        .run(&target, &forget, None, None, None, false, &never)
        .await
        .unwrap();
    engine.deletions.done(&repos[1], &[there]).await.unwrap();
    backup().await;
    let of_first = |one: &Deletion| one.made == first.made;
    assert!(
        waits().iter().filter(|one| of_first(one)).all(|one| one.kept_by == "ann"),
        "{:?}",
        waits()
    );
    assert_eq!(waits().iter().filter(|one| of_first(one)).count(), 2);
    assert_eq!(*told.lock().unwrap(), 4, "the second one alone is new, in both");
}

/// A repair writes the snapshots of a damaged repository again, without what it has lost. The copy keeps its whole ones,
/// though the retention keeps one alone of two of the same moment; also when it takes from a repository that lets
/// nothing go only those that the retention keeps.
#[tokio::test]
async fn a_repair_takes_nothing_from_the_copy() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, repos, _) = plan_with_a_copy(dir.path()).await;
    let (store, docs) = (Arc::clone(&engine.store), dir.path().join("data/docs"));
    let keep = async |last: u64| {
        let mut document = serde_json::to_value(store.config().plan(&repos[0]).unwrap()).unwrap();
        document["retention"] = json!({"keep_last": last, "keep_daily": 0, "keep_weekly": 0, "keep_monthly": 0});
        store.save_plan(Some(&repos[0]), &document).await.unwrap();
    };
    // Which snapshots of a repository have the first file, the oldest first.
    let have = |repo: &str| -> Vec<bool> {
        let folder = PathBuf::from(&store.config().repo(repo).unwrap().url);
        let told: Value = serde_json::from_str(&std::fs::read_to_string(folder.join("repo.json")).unwrap()).unwrap();
        let mut all: Vec<&Value> = told["snapshots"].as_array().unwrap().iter().collect();
        all.retain(|one| !one["tags"].to_string().contains(crate::config::CONFIG_TAG));
        all.sort_by_key(|one| ahead::made_at(one));
        let file = docs.join("a.txt");
        let of = |one: &&Value| {
            folder
                .join("data")
                .join(one["id"].as_str().unwrap())
                .join(file.strip_prefix("/").unwrap())
        };
        all.iter().map(|one| of(one).exists()).collect()
    };
    std::fs::remove_file(docs.join("a.txt")).unwrap();
    std::fs::write(docs.join("b.txt"), "since then").unwrap();
    std::fs::write(dir.path().join("lost"), "a.txt").unwrap();
    let repair = json!({"args": ["repair", "snapshots", "--forget"]});
    let op = run(&engine, COMMAND, &repos[0], Some(&repos[0]), repair).await;
    assert_eq!(op.status(), SUCCESS, "{:?}", op.with_log());
    assert_eq!(repos.each_ref().map(|repo| have(repo)), [[false], [true]]);
    let backup = async || {
        let told = run(&engine, BACKUP, &repos[0], Some(&repos[0]), Value::Null).await.with_log();
        assert_eq!(told["status"], SUCCESS, "{told}");
        assert!(
            told["log"].to_string().contains("1 of the snapshots are not copied to "),
            "{told}"
        );
    };
    keep(3).await;
    backup().await;
    backup().await;
    assert_eq!(
        repos.each_ref().map(|repo| have(repo)),
        [[false, false, false], [true, false, false]]
    );
    keep(4).await;
    let near = store.config().repo(&repos[0]).unwrap().storage.clone();
    store.edit_config(|config| config.storages.iter_mut().find(|s| s.id == near).unwrap().append_only = true);
    backup().await;
    assert_eq!(have(&repos[1]), [true, false, false, false]);
}

/// Beside a snapshot dated years ahead, which the retention would keep in the place of the one just made,
/// the copy of a repository that lets nothing go takes them all, and forgets none.
#[tokio::test]
async fn a_copy_takes_the_new_ones_beside_one_of_the_future() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, _, _) = setup(dir.path()).await;
    let store = Arc::clone(&engine.store);
    let near = store.config().storages[0].id.clone();
    let far = local_storage(&store, dir.path(), "far").await;
    let keep = json!({"keep_last": 1, "keep_daily": 0, "keep_weekly": 0, "keep_monthly": 0});
    let extra = json!({"retention": keep, "replicas": [{"storage": far, "path": "copy"}]});
    let plan = plan_on(&store, dir.path(), &near, "kept", extra).await;
    let copy = plan.replicas[0].id.clone();
    store.edit_config(|config| config.storages.iter_mut().find(|s| s.id == near).unwrap().append_only = true);
    let restic = async |repo: &str, arguments: &[&str]| {
        let target = store.target(store.config().repo(repo).unwrap(), None).unwrap();
        let arguments: Vec<String> = arguments.iter().map(ToString::to_string).collect();
        let never = CancellationToken::new();
        let done = engine.restic.run(&target, &arguments, None, None, None, false, &never).await;
        assert_eq!(done.unwrap().exit_code, 0, "{arguments:?}");
    };
    for repo in [&plan.id, &copy] {
        restic(repo, &["init"]).await;
    }
    let data = dir.path().join("data").to_string_lossy().into_owned();
    let tag = format!("--tag={}", plan.tag());
    restic(&plan.id, &["backup", "--time=2096-01-01 00:00:00", &tag, "--", &data]).await;
    let years = async |repo: &str| {
        let target = store.target(store.config().repo(repo).unwrap(), None).unwrap();
        let listed = engine
            .restic
            .json(&target, &["snapshots", &tag], &CancellationToken::new())
            .await
            .unwrap();
        let ahead = |one: &&Value| one["time"].as_str().unwrap().starts_with("2096");
        let all = listed.as_array().unwrap();
        (all.len(), all.iter().filter(ahead).count())
    };
    for night in 1..=2 {
        let op = run(&engine, BACKUP, &plan.id, Some(&plan.id), Value::Null).await;
        assert_eq!(
            (op.status(), op.error_code()),
            (WARNING.to_string(), Some("clock_wrong".into()))
        );
        assert_eq!((years(&plan.id).await, years(&copy).await), ((night + 1, 1), (night + 1, 1)));
    }
}

/// A backup that has no key says why: none is set, or the file with all of them cannot be read, where to
/// set one is no advice.
#[tokio::test]
async fn keys_that_cannot_be_read_are_not_keys_that_are_not_set() {
    for (spoilt, code) in [(true, "config_broken"), (false, "global_key_unset")] {
        let dir = tempfile::tempdir().unwrap();
        let (engine, repo, plan) = setup(dir.path()).await;
        drop(engine);
        let secrets = dir.path().join("secrets.json");
        if spoilt {
            std::fs::write(&secrets, "{\"repo_keys\": {").unwrap();
        } else {
            std::fs::remove_file(&secrets).unwrap();
        }
        let store = Arc::new(store_in(dir.path()));
        assert_eq!(store.broken().is_some(), spoilt);
        let (restic, _) = fake_restic(dir.path());
        let logs = LogBuffer::new(1000, false);
        let engine = Engine::new(store, Arc::new(restic), logs, "h", dir.path().join("tmp"), false);
        let op = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await;
        assert_eq!((op.status(), op.error_code().as_deref()), (FAILED.to_string(), Some(code)));
        let said = op.with_log()["error"].as_str().unwrap().to_string();
        assert_eq!(said.contains("secrets.json is damaged"), spoilt, "{said}");
    }
}

/// The parent of a backup is one of this machine that has all its folders, which restic finds by itself, a
/// folder that is back after a night away among them. With a new folder in the plan there is none: then
/// it is the last one of the plan, and the other folders are not read again. Nor are they when the
/// machine has another name, as a container at each update.
#[tokio::test]
async fn a_backup_goes_on_from_the_last_of_its_plan() {
    let dir = tempfile::tempdir().unwrap();
    let (before, repo, plan) = setup(dir.path()).await;
    let named = |host: &str| {
        let (restic, commands) = fake_restic(dir.path());
        let logs = LogBuffer::new(1000, false);
        let tmp = dir.path().join("tmp");
        let engine = Engine::new(Arc::clone(&before.store), Arc::new(restic), logs, host, tmp, false);
        (engine, commands)
    };
    let folder = |name: &str| dir.path().join("data").join(name).to_string_lossy().into_owned();
    let plan_of = async |names: &[&str]| {
        for name in names {
            std::fs::create_dir_all(folder(name)).unwrap();
        }
        let mut document = serde_json::to_value(before.store.config().plan(&plan).unwrap()).unwrap();
        document["paths"] = names.iter().map(|name| folder(name)).collect();
        document["retries"] = json!(0);
        before.store.save_plan(Some(&plan), &document).await.unwrap();
        before.accept_stands(&plan).await;
    };
    let by = async |host: &str, status: &str| {
        let (engine, commands) = named(host);
        assert_eq!(run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await.status(), status);
        let told = commands.lock().unwrap();
        let line = told.iter().rev().find(|line| line.contains("backup --json")).unwrap();
        let by = line.split(' ').find_map(|word| word.strip_prefix("--group-by="));
        by.unwrap_or("its own way").to_string()
    };
    let sets = || {
        let kept = before.history.get_meta(&format!("backed_up:{plan}")).unwrap().unwrap();
        serde_json::from_str::<Value>(&kept).unwrap()["sets"].clone()
    };
    plan_of(&["docs", "films"]).await;
    assert_eq!(
        by("nas", SUCCESS).await,
        "paths",
        "nothing is known of the backups there were"
    );
    assert_eq!(by("nas", SUCCESS).await, "its own way");
    // One more folder: once, then there is one that has them all.
    plan_of(&["docs", "films", "mail"]).await;
    assert_eq!(by("nas", SUCCESS).await, "tags");
    assert_eq!(by("nas", SUCCESS).await, "its own way");
    let all = json!([[folder("docs"), folder("films"), folder("mail")]]);
    assert_eq!(sets(), all, "one with fewer is no use");
    // One away for a night, then back: the backup of before has them all.
    std::fs::remove_dir(folder("films")).unwrap();
    assert_eq!(by("nas", WARNING).await, "its own way");
    std::fs::create_dir(folder("films")).unwrap();
    assert_eq!(by("nas", SUCCESS).await, "its own way");
    // Another name: once for each.
    assert_eq!(by("3f2a9c81d0be", SUCCESS).await, "paths");
    assert_eq!(by("3f2a9c81d0be", SUCCESS).await, "its own way");
    assert_eq!(sets(), all);
    // Another folder in the place of one: the last backup has most of them.
    plan_of(&["docs", "mail", "photos"]).await;
    assert_eq!(by("8c41e77a02d9", SUCCESS).await, "tags");
    assert_eq!(sets().as_array().unwrap().len(), 2);
}

/// Of a FAT or an exFAT, a card or most USB disks, the size and the time of the last write tell what
/// changed: by the rest, which Linux makes up at each mount, all of it would be read again. When a plan
/// has a folder elsewhere too, or a disk mounted inside, there the rest counts.
#[tokio::test]
async fn a_card_is_not_read_again_at_each_mount() {
    let dir = tempfile::tempdir().unwrap();
    let (before, repo, plan) = setup(dir.path()).await;
    let (restic, commands) = fake_restic(dir.path());
    let (logs, tmp) = (LogBuffer::new(1000, false), dir.path().join("tmp"));
    let engine = Engine::new(Arc::clone(&before.store), Arc::new(restic), logs, "nas", tmp, false);
    let paths = crate::disks::tests::paths_in(dir.path());
    let mountinfo = paths.mountinfo.clone();
    engine.set_disks(Arc::new(crate::disks::Watch::new(paths)));
    let data = std::fs::canonicalize(dir.path().join("data")).unwrap();
    let at = |name: &str| data.join(name).to_string_lossy().into_owned();
    let (docs, card, inside) = (at("docs"), at("card"), at("card/inside"));
    std::fs::create_dir(&card).unwrap();
    std::fs::write(at("card/photo.jpg"), "x").unwrap();
    let mut document = serde_json::to_value(before.store.config().plan(&plan).unwrap()).unwrap();
    document["paths"] = json!([docs, card]);
    document["retries"] = json!(0);
    before.store.save_plan(Some(&plan), &document).await.unwrap();
    let aside = async |mounts: &[(&str, &str, &str)], status: &str| {
        std::fs::write(&mountinfo, mounted_now(mounts)).unwrap();
        let told = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await.with_log();
        assert_eq!(told["status"], status, "{told}");
        let told = commands.lock().unwrap();
        let line = told.iter().rev().find(|line| line.contains("backup --json")).unwrap();
        line.split(' ').any(|word| word == "--ignore-inode")
    };
    let (first, second) = ((docs.as_str(), "vfat", "/dev/sdb1"), (card.as_str(), "exfat", "/dev/sdc1"));
    assert!(!aside(&[], SUCCESS).await);
    assert!(!aside(&[second], SUCCESS).await, "the documents are elsewhere");
    assert!(aside(&[first, second], SUCCESS).await);
    assert!(!aside(&[first, second, (&inside, "ext4", "/dev/sdd1")], SUCCESS).await);
    // The one that is not plugged in is an empty folder of the system's disk, and is left out.
    std::fs::remove_file(at("docs/a.txt")).unwrap();
    assert!(aside(&[second], WARNING).await);
}

/// On a storage that refuses deletions, a backup leaves the retention to it, and a forget,
/// a prune or a console command that writes is refused; reading still runs.
#[tokio::test]
async fn append_only_storages_are_never_pruned() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, repo, plan) = setup(dir.path()).await;
    let storage = engine.store.config().repo(&repo).unwrap().storage.clone();
    let prunes = |engine: &Arc<Engine>| {
        crate::scheduler::schedules_of(&engine.store.config())
            .iter()
            .any(|s| s.repo == repo && s.kind == PRUNE)
    };
    engine.store.edit_config(|config| {
        for r in &mut config.repos {
            r.prune_schedule = "0 4 * * 0".into();
        }
    });
    assert!(prunes(&engine));
    engine.store.edit_config(|config| {
        for s in &mut config.storages {
            if s.id == storage {
                s.append_only = true;
            }
        }
    });
    let op = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await;
    assert_eq!(op.status(), SUCCESS);
    assert!(op.row().summary.unwrap().get("forgot").is_none());
    let log = op.with_log()["log"].to_string();
    assert!(log.contains("Retention not applied in"), "{log}");
    for (kind, params) in [
        (FORGET, Value::Null),
        (FORGET, json!({"snapshots": ["abcdef12"]})),
        (PRUNE, Value::Null),
        (COMMAND, json!({"args": ["tag", "--add", "x", "latest"]})),
    ] {
        let op = run(&engine, kind, &repo, Some(&plan), params).await;
        assert_eq!(op.error_code().as_deref(), Some("storage_append_only"), "{kind}");
    }
    let op = run(&engine, COMMAND, &repo, Some(&plan), json!({"args": ["snapshots"]})).await;
    assert_eq!(op.status(), SUCCESS);
    // The scheduler leaves its prune out.
    assert!(!prunes(&engine));
}

/// The maintenance of an append-only REST server goes to its maintenance address with the
/// login typed, applies the retention and prunes; the storage's own login is refused there.
#[tokio::test]
async fn maintains_append_only_storages() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, local_repo, _) = setup(dir.path()).await;
    let nas = engine
        .store
        .save_storage(
            None,
            &json!({"name": "nas", "kind": "rest", "location": "http://nas.test:8000/", "append_only": true,
                "maintenance_location": "http://nas.test:8001/",
                "secrets": {"RESTIC_REST_USERNAME": "writer", "RESTIC_REST_PASSWORD": "writer-pass"}}),
        )
        .await
        .unwrap()
        .id;
    let plan = plan_on(
        &engine.store,
        dir.path(),
        &nas,
        "docs",
        json!({"name": "Docs", "retention": {"keep_last": 1, "keep_daily": 0, "keep_weekly": 0, "keep_monthly": 0}}),
    )
    .await;
    let repo = engine.store.config().repo(&plan.id).unwrap().clone();
    let target = engine.store.target(&repo, None).unwrap();
    assert_eq!(target.env["RESTIC_REST_USERNAME"], "writer");
    let init = engine
        .restic
        .run(&target, &["init".into()], None, None, None, false, &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(init.exit_code, 0);
    std::fs::write(dir.path().join("rest-deleters"), "admin").unwrap();
    for _ in 0..2 {
        let op = run(&engine, BACKUP, &repo.id, Some(&plan.id), Value::Null).await;
        assert_eq!(op.status(), SUCCESS, "{}", op.with_log());
    }
    let maintain = |login: Value| json!({"login": login, "retention": true, "prune": true});
    // Its own login cannot delete there.
    let op = run(
        &engine,
        MAINTAIN,
        &repo.id,
        None,
        maintain(json!({"user": "writer", "password": "w"})),
    )
    .await;
    assert_eq!(op.status(), crate::history::FAILED);
    let admin = maintain(json!({"user": "admin", "password": "secret-typed"}));
    // While the retention waits, the prune alone.
    let kept = format!("stood:{}", plan.id);
    engine
        .history
        .set_meta(&kept, &json!({"files": 9, "on": {}, "waits": true}).to_string())
        .unwrap();
    let op = run(&engine, MAINTAIN, &repo.id, None, admin.clone()).await;
    assert_eq!(
        (op.status().as_str(), op.error_code().as_deref()),
        (WARNING, Some("retention_waits"))
    );
    let told = op.with_log();
    assert!(told["summary"]["forgot"].is_null(), "{told}");
    assert!(told["log"].to_string().contains("removing 12 old packs"), "{told}");
    engine.history.delete_meta(&kept).unwrap();
    let op = run(&engine, MAINTAIN, &repo.id, None, admin).await;
    assert_eq!(op.status(), SUCCESS, "{}", op.with_log());
    assert_eq!(op.row().summary.unwrap()["forgot"], json!(1));
    let log = op.with_log()["log"].to_string();
    assert!(log.contains("Maintenance of Docs") && !log.contains("secret-typed"), "{log}");
    // Only for an append-only storage, and only the provider's own options for rclone.
    let op = run(&engine, MAINTAIN, &local_repo, None, maintain(json!({}))).await;
    assert_eq!(op.error_code().as_deref(), Some("not_append_only"));
    let storage = crate::config::storage_from_json(
        &json!({"name": "S3", "kind": "rclone", "rclone_type": "s3", "options": {"provider": "AWS"}, "append_only": true}),
        "bkt00000",
        None,
    )
    .unwrap();
    let mut target = Target::default();
    let login = |pairs: &[(&str, &str)]| pairs.iter().map(|(k, v)| ((*k).to_string(), (*v).to_string())).collect();
    maintenance_target(
        &storage,
        &repo,
        &mut target,
        None,
        &login(&[("secret_access_key", "s"), ("access_key_id", "a")]),
    )
    .unwrap();
    assert_eq!(target.env["RCLONE_CONFIG_BKT00000_SECRET_ACCESS_KEY"], "s");
    assert_eq!(target.env["RCLONE_CONFIG_BKT00000_ACCESS_KEY_ID"], "a");
    let refused = maintenance_target(&storage, &repo, &mut target, None, &login(&[("type", "local")]));
    assert_eq!(refused.unwrap_err().code(), "option_not_allowed");
    // On Backblaze B2 what a maintenance deletes is gone; for all the rest restic's locks are hidden.
    let b2 = json!({"name": "B2", "kind": "rclone", "rclone_type": "b2", "options": {"account": "a"}, "append_only": true});
    let b2 = engine.store.save_storage(None, &b2).await.unwrap();
    let on_b2 = plan_on(&engine.store, dir.path(), &b2.id, "bucket/b2", json!({})).await;
    let on_b2 = engine.store.config().repo(&on_b2.id).unwrap().clone();
    let mut target = engine.store.target(&on_b2, None).unwrap();
    assert!(target.hides && !engine.store.target(&repo, None).unwrap().hides);
    maintenance_target(&b2, &on_b2, &mut target, None, &login(&[("key", "k")])).unwrap();
    assert!(!target.hides);
    // A password of rclone is given obscured, as rclone reads it; a key as it is.
    engine.set_sources(
        Arc::new(crate::rclone::tests::fake_rclone(dir.path())),
        dir.path().join("staging"),
    );
    let sftp = crate::config::storage_from_json(
        &json!({"name": "Sftp", "kind": "rclone", "rclone_type": "sftp", "options": {"host": "nas.test"}, "append_only": true}),
        "sftp0000",
        None,
    )
    .unwrap();
    let typed = engine
        .maintenance_login(&sftp, login(&[("user", "admin"), ("pass", "hunter2")]))
        .await
        .unwrap();
    assert_eq!(
        (typed["user"].as_str(), typed["pass"].as_str()),
        ("admin", "obscured-2retnuh")
    );
    // The name of who logs in may be that of a folder: the log hides the password alone.
    let mut target = Target::default();
    maintenance_target(&sftp, &repo, &mut target, None, &typed).unwrap();
    assert_eq!(target.plain["RCLONE_CONFIG_SFTP0000_USER"], "admin");
    assert_eq!(target.secrets(), ["", "obscured-2retnuh"]);
    let typed = engine
        .maintenance_login(&storage, login(&[("secret_access_key", "s")]))
        .await
        .unwrap();
    assert_eq!(typed["secret_access_key"], "s");
    // A REST address with a login in it is refused; one of its own is used.
    let nas = engine.store.config().storage(&repo.storage).unwrap().clone();
    let mut target = Target::default();
    let refused = maintenance_target(&nas, &repo, &mut target, Some("http://u:p@nas.test:9/"), &login(&[]));
    assert_eq!(refused.unwrap_err().code(), "location_invalid");
    maintenance_target(&nas, &repo, &mut target, Some("https://other.test/"), &login(&[])).unwrap();
    assert_eq!(target.url, "rest:https://other.test/docs");
    assert!(!target.env.contains_key("RESTIC_REST_USERNAME"));
}

#[tokio::test]
async fn interrupted_backups_resume() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, repo, plan) = setup(dir.path()).await;
    let store = Arc::clone(&engine.store);
    // A first backup gives the estimate.
    let op = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await;
    assert_eq!(op.status(), SUCCESS, "{:?}", op.with_log());
    // A before hook that waits while a flag exists: the backup is stopped inside it.
    let hooks = dir.path().join("hooks");
    std::fs::set_permissions(&hooks, std::fs::Permissions::from_mode(0o755)).unwrap();
    let flag = dir.path().join("hold");
    std::fs::write(&flag, "").unwrap();
    let script = hooks.join("wait.sh");
    program(
        &script,
        &format!(
            "#!/bin/sh
while [ -e {} ]; do sleep 0.05; done
",
            flag.display()
        ),
    );
    let mut document = serde_json::to_value(store.config().plan(&plan).unwrap()).unwrap();
    document["hooks"] = json!({"before": "wait.sh"});
    store.save_plan(Some(&plan), &document).await.unwrap();
    let op = engine
        .submit(BACKUP, &repo, Some(&plan), "manual", Value::Null)
        .await
        .unwrap();
    let saved = loop {
        let record = engine.history.get(op.id).unwrap().unwrap();
        if record.progress.as_ref().is_some_and(|p| p["phase"] == "before_hook") {
            break record;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert_eq!(saved.row.status, RUNNING);
    assert_eq!(saved.progress.unwrap()["estimate_files"], 1);
    assert_eq!(op.public()["progress"]["estimate_bytes"], 5);
    engine.stop().await;
    let left = engine.history.get(op.id).unwrap().unwrap();
    assert_eq!(left.row.status, RUNNING);
    assert!(left.log.unwrap().iter().any(|l| l.contains("Interrupted by a stop")));
    assert_eq!(left.row.summary.unwrap()[STOPPED], true);
    let has = |engine: &Engine, op: i64, begins: &str| {
        let told = steps::tests::told(&engine.steps, op);
        told.iter().filter(|(.., text)| text.starts_with(begins)).count()
    };
    let cut = "Cut in the middle";
    assert_eq!(has(&engine, op.id, "End: the before hook wait.sh was stopped, after "), 1);
    std::fs::remove_file(&flag).unwrap();
    drop(store);
    drop(engine);
    // The next start: queued again first, as a resume.
    let restart = |dir: &std::path::Path| {
        let store = Arc::new(store_in(dir));
        let (restic, _) = fake_restic(dir);
        Engine::new(
            store,
            Arc::new(restic),
            LogBuffer::new(1000, false),
            "testhost",
            dir.join("tmp"),
            false,
        )
    };
    let engine = restart(dir.path());
    engine.resume().await;
    let ops = engine.status("");
    assert_eq!(ops.len(), 1);
    assert_eq!(ops[0]["trigger"], RESUME);
    let resumed = engine.active(ops[0]["id"].as_i64().unwrap()).unwrap();
    resumed.finished().await;
    assert_eq!(resumed.status(), SUCCESS, "{:?}", resumed.with_log());
    let summary = resumed.row().summary.unwrap();
    assert_eq!(summary["resumes"], 1);
    assert_eq!(summary["resumed_from"], op.id);
    let old = engine.history.get(op.id).unwrap().unwrap();
    assert_eq!(old.row.status, history::INTERRUPTED);
    assert_eq!(old.progress.unwrap()["phase"], "before_hook");
    assert_eq!(has(&engine, resumed.id, "End: the before hook wait.sh ended well, after "), 1);
    // It said itself that it was stopped.
    assert_eq!(
        (has(&engine, op.id, "Interrupted by a stop"), has(&engine, op.id, cut)),
        (1, 0)
    );
    assert!(engine.history.get(resumed.id).unwrap().unwrap().progress.is_none());
    // A second resume() finds nothing.
    engine.resume().await;
    assert_eq!(engine.active_count(), 0);
    // How many times it was is written down before anything else is done: it may bring the host down at once.
    std::fs::write(&flag, "").unwrap();
    let op = engine
        .submit(
            BACKUP,
            &repo,
            Some(&plan),
            RESUME,
            json!({"resumes": 2, CUTS: 2, "resumed_from": 1}),
        )
        .await
        .unwrap();
    while lock(&op.state).phase != "before_hook" {
        tokio::task::yield_now().await;
    }
    assert_eq!(engine.history.get(op.id).unwrap().unwrap().row.summary.unwrap()[CUTS], 2);
    std::fs::remove_file(&flag).unwrap();
    assert_eq!(soon(&op).await.0, SUCCESS);
    // Two of a plan were under way, one beside the copies of the other: one is enough.
    let mut row = OpRow {
        kind: BACKUP.into(),
        plan: Some(plan.clone()),
        repo: Some(repo.clone()),
        status: RUNNING.into(),
        queued: history::now(),
        attempt: 1,
        ..OpRow::default()
    };
    let two = [0, 1].map(|_| engine.history.add(&row).unwrap());
    let engine = {
        drop(engine);
        restart(dir.path())
    };
    engine.resume().await;
    // Nobody told these two to stop: their extended logs end with that.
    assert_eq!(two.map(|op| has(&engine, op, cut)), [1, 1]);
    let again = engine.status("");
    let told = format!("#{} is not queued again: #{} does the same", two[1], again[0]["id"]);
    assert_eq!((again.len(), &again[0]["trigger"]), (1, &json!(RESUME)));
    assert!(engine.logs.since(0).iter().any(|line| line.text == told), "{told}");
    engine.active(again[0]["id"].as_i64().unwrap()).unwrap().finished().await;
    row.trigger = RESUME.into();
    let interrupted = |engine: &Engine, summary: Value| {
        let row = OpRow {
            summary: Some(summary),
            ..row.clone()
        };
        let id = engine.history.add(&row).unwrap();
        engine.history.update(id, &row, None).unwrap();
    };
    // Interrupted MAX_RESUMES times already, or of a plan with resume off: not queued again. Not so when
    // QuickRest was stopped, as on a machine that is turned off each evening: it goes on however many they were.
    let mut engine = engine;
    for (summary, cuts) in [
        (json!({"resumes": 30, CUTS: 0, STOPPED: true}), 0),
        (json!({"resumes": 30, CUTS: MAX_RESUMES, STOPPED: true}), 0),
        (json!({"resumes": 30, CUTS: MAX_RESUMES - 1}), MAX_RESUMES),
    ] {
        interrupted(&engine, summary);
        engine = {
            drop(engine);
            restart(dir.path())
        };
        assert!(engine.resume().await.is_empty());
        let again = engine.active(engine.status("")[0]["id"].as_i64().unwrap()).unwrap();
        let (status, told) = soon(&again).await;
        let summary = &told["summary"];
        assert_eq!(
            (status.as_str(), &summary["resumes"], &summary[CUTS]),
            (SUCCESS, &json!(31), &json!(cuts))
        );
    }
    interrupted(&engine, json!({"resumes": MAX_RESUMES, CUTS: MAX_RESUMES}));
    let engine = {
        drop(engine);
        restart(dir.path())
    };
    let left = engine.resume().await;
    assert_eq!((left.len(), left[0].row.kind.as_str()), (1, BACKUP));
    assert_eq!(engine.active_count(), 0);
    assert!(engine.logs.since(0).iter().any(|l| l.text.contains("not queued again")));
    // A restore does not go on either, and is given back to be told: its files are half there.
    let row = OpRow {
        kind: RESTORE.into(),
        repo: Some(repo.clone()),
        status: RUNNING.into(),
        queued: 1.0,
        ..OpRow::default()
    };
    let stopped = engine.history.add(&row).unwrap();
    let engine = {
        drop(engine);
        restart(dir.path())
    };
    let left = engine.resume().await;
    assert_eq!((left.len(), left[0].id, engine.active_count()), (1, stopped, 0));
    let mut document = serde_json::to_value(engine.store.config().plan(&plan).unwrap()).unwrap();
    document["resume"] = json!(false);
    engine.store.save_plan(Some(&plan), &document).await.unwrap();
    let row = OpRow {
        kind: BACKUP.into(),
        plan: Some(plan.clone()),
        repo: Some(repo.clone()),
        trigger: "manual".into(),
        status: QUEUED.into(),
        queued: history::now(),
        attempt: 1,
        ..OpRow::default()
    };
    engine.history.add(&row).unwrap();
    let engine = {
        drop(engine);
        restart(dir.path())
    };
    engine.resume().await;
    assert_eq!(engine.active_count(), 0);
}

/// A file that was being prepared for download when QuickRest stopped is prepared again at the next start, as it was
/// asked and for whom: from its beginning, so not more than some times, and not when it was asked for longer ago
/// than a file is kept.
#[tokio::test]
async fn a_file_being_prepared_is_prepared_again_after_a_stop() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, repo, plan) = setup(dir.path()).await;
    let ready = Arc::new(crate::archives::Archives::new(dir.path().join("downloads")));
    engine.set_archives(Arc::clone(&ready));
    let made = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await;
    let snapshot = made.row().summary.unwrap()["snapshot_id"].clone();
    let docs = dir.path().join("data/docs");
    std::fs::write(dir.path().join("dump-hangs"), "").unwrap();
    let asked = json!({"snapshot": "latest", "path": docs, "archive": "tar", "by": "ann", NOTIFY: true});
    let op = engine.submit(ARCHIVE, &repo, None, "manual", asked.clone()).await.unwrap();
    while op.public()["progress"]["phase"] != "archive" {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    // One that waits behind it is written down with what it is of, should the power go away now.
    let queued = engine.submit(ARCHIVE, &repo, None, "manual", asked).await.unwrap();
    let written = |id: i64| engine.history.get(id).unwrap().unwrap().row;
    while written(queued.id).summary.is_none() {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(written(queued.id).status, QUEUED);
    assert_eq!(written(queued.id).summary.unwrap()["path"], json!(docs));
    assert!(engine.cancel(queued.id).await);
    engine.stop().await;
    let left = engine.history.get(op.id).unwrap().unwrap().row;
    assert_eq!(left.status, RUNNING);
    let what = json!({
        "path": docs, "archive": "tar", "snapshot_id": snapshot, "by": "ann", NOTIFY: true, STOPPED: true,
    });
    assert_eq!(left.summary, Some(what.clone()));
    std::fs::remove_file(dir.path().join("dump-hangs")).unwrap();
    let restart = |engine: Arc<Engine>| {
        drop(engine);
        let store = Arc::new(store_in(dir.path()));
        let (restic, _) = fake_restic(dir.path());
        let logs = LogBuffer::new(1000, false);
        let engine = Engine::new(store, Arc::new(restic), logs, "testhost", dir.path().join("tmp"), false);
        engine.set_archives(Arc::clone(&ready));
        engine
    };
    let mut engine = restart(engine);
    assert!(engine.resume().await.is_empty());
    let under = engine.status("");
    assert_eq!(
        (under.len(), &under[0]["kind"], &under[0]["trigger"]),
        (1, &json!(ARCHIVE), &json!(RESUME))
    );
    let again = engine.active(under[0]["id"].as_i64().unwrap()).unwrap();
    let (status, told) = soon(&again).await;
    assert_eq!(status, SUCCESS, "{told}");
    assert_eq!(
        (&told["summary"]["resumes"], &told["summary"]["resumed_from"]),
        (&json!(1), &json!(op.id))
    );
    // Who asked to be told once it is ready is told all the same.
    assert_eq!(told["summary"][NOTIFY], true);
    let one = &ready.of(&repo)[0];
    assert_eq!(
        (told["summary"]["ready"].as_str(), one.by.as_str()),
        (Some(one.id.as_str()), "ann")
    );
    // The last that is taken up; one more; one that was asked for too long ago; one of a repository that is gone.
    for (resumes, hours, of, taken) in [
        (MAX_RESUMES - 1, 0.0, repo.as_str(), true),
        (MAX_RESUMES, 0.0, repo.as_str(), false),
        (0, 25.0, repo.as_str(), false),
        (0, 0.0, "gone0000", false),
    ] {
        let mut summary = what.clone();
        summary["resumes"] = json!(resumes);
        let row = OpRow {
            kind: ARCHIVE.into(),
            repo: Some(of.into()),
            status: RUNNING.into(),
            queued: history::now() - hours * 3600.0,
            summary: Some(summary),
            attempt: 1,
            ..OpRow::default()
        };
        let id = engine.history.add(&row).unwrap();
        engine.history.update(id, &row, None).unwrap();
        engine = restart(engine);
        let left = engine.resume().await;
        // The one that was interrupted too many times is told to who waits for it.
        assert_eq!(left.len(), usize::from(resumes == MAX_RESUMES), "{resumes} {hours}");
        assert_eq!(engine.active_count(), usize::from(taken), "{resumes} {hours}");
        for op in engine.status("") {
            let op = engine.active(op["id"].as_i64().unwrap()).unwrap();
            op.finished().await;
            // Counted on, or there would be no last time.
            assert_eq!(op.row().summary.unwrap()["resumes"], json!(resumes + 1));
        }
    }
}

#[tokio::test]
async fn checks_rotate_over_slices() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, repo, plan) = setup(dir.path()).await;
    let mut document = serde_json::to_value(engine.store.config().plan(&plan).unwrap()).unwrap();
    document["check_subset"] = json!("*/3");
    engine.store.save_plan(Some(&plan), &document).await.unwrap();
    let mut slices = Vec::new();
    for _ in 0..4 {
        let op = run(&engine, CHECK, &repo, None, Value::Null).await;
        assert_eq!(op.status(), SUCCESS, "{:?}", op.with_log());
        slices.push(op.row().summary.unwrap()["slice"].as_str().unwrap().to_string());
    }
    assert_eq!(slices, ["1/3", "2/3", "3/3", "1/3"]);
    // Fewer slices now: the next one stays inside them.
    document["check_subset"] = json!("*/2");
    engine.store.save_plan(Some(&plan), &document).await.unwrap();
    let op = run(&engine, CHECK, &repo, None, Value::Null).await;
    assert_eq!(op.row().summary.unwrap()["slice"], "2/2");
    // A fixed share has no slice.
    document["check_subset"] = json!("10%");
    engine.store.save_plan(Some(&plan), &document).await.unwrap();
    let op = run(&engine, CHECK, &repo, None, Value::Null).await;
    assert!(op.row().summary.is_none());
}

/// How fast an operation goes is told with how far it is, and forgotten when it begins something else. Restic tells in
/// words of its own how much a restore has gone through.
#[tokio::test]
async fn how_fast_it_goes_is_told() {
    let status = json!({"message_type": "status", "total_bytes": 100, "bytes_restored": 30, "bytes_skipped": 20});
    let restored = progress_of(&status);
    assert_eq!((&restored["bytes_done"], &restored["total_bytes"]), (&json!(50), &json!(100)));
    // What is none it leaves out: nothing done yet, or nothing but what was there already; and before it knows of how many.
    for (status, done) in [
        (json!({"total_bytes": 100}), json!(0)),
        (json!({"total_bytes": 100, "bytes_skipped": 20}), json!(20)),
        (json!({"total_bytes": 100, "bytes_done": 7}), json!(7)),
        (json!({"seconds_elapsed": 1}), Value::Null),
    ] {
        assert_eq!(
            progress_of(&status).get("bytes_done").cloned().unwrap_or_default(),
            done,
            "{status}"
        );
    }
    let dir = tempfile::tempdir().unwrap();
    let (engine, repo, plan) = setup(dir.path()).await;
    let op = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await;
    let told = |bytes: u64| {
        op.progress(json!({"bytes_done": bytes}).as_object().cloned().unwrap());
        lock(&op.state).progress.get("bytes_per_second").and_then(Value::as_u64)
    };
    op.phase("backup");
    assert_eq!(told(0), None);
    tokio::time::sleep(Duration::from_millis(2100)).await;
    let speed = told(1_000_000).unwrap();
    assert!((50_000..=480_000).contains(&speed), "{speed}");
    op.phase("replicas");
    assert_eq!(told(1_000_000), None);
}

/// What rclone says that it carries (2.5 MiB a second here) is told while a backup, its copy and a restore go on, and is not
/// in their logs.
#[tokio::test]
async fn what_rclone_carries_is_told() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, [repo, _], mut back) = plan_with_a_copy(dir.path()).await;
    back["backup_first"] = json!(false);
    let (carries, waits) = (dir.path().join("carries"), dir.path().join("counts-wait"));
    let said = |op: &Operation| op.public()["progress"]["bytes_per_second"].clone();
    // Two connections to a disk, and packs of 16 MiB.
    for (kind, params, phase, by) in [
        (BACKUP, Value::Null, "backup", Pace::sending(32 << 20)),
        (BACKUP, Value::Null, "replicas", Pace::default()),
        (RESTORE, back, "restore", Pace::fetching(32 << 20)),
    ] {
        if phase == "replicas" {
            std::fs::write(&waits, "packs copied").unwrap();
        } else {
            std::fs::write(&carries, "2.500 MiB/s").unwrap();
        }
        let op = engine.submit(kind, &repo, Some(&repo), "manual", params).await.unwrap();
        until(|| op.public()["progress"]["phase"] == phase && op.public()["progress"]["bytes_done"].is_number()).await;
        if phase == "replicas" {
            // When it carries nothing the copy goes by its own count, as before.
            std::fs::write(&carries, "0 B/s").unwrap();
            tokio::time::sleep(Duration::from_millis(500)).await;
            assert_eq!(said(&op), (8 << 20) / 80);
        }
        std::fs::write(&carries, "2.500 MiB/s").unwrap();
        until(|| said(&op) == 2_621_440).await;
        assert!(lock(&op.state).pace.is_like(&by), "{phase}: {:?}", lock(&op.state).pace);
        std::fs::remove_file(&carries).unwrap();
        let _ = std::fs::remove_file(&waits);
        let (status, told) = soon(&op).await;
        assert_eq!(status, SUCCESS, "{told}");
        assert!(!told["log"].to_string().contains("NOTICE"), "{told}");
    }
}

/// Wait until something is so, which has to be soon.
async fn until(is: impl Fn() -> bool) {
    for _ in 0..1000 {
        if is() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("it did not come to that");
}

/// How far a copy, a check and a prune are is told from the words of restic while they go on: so many of how many, what
/// share that is, and how long the rest takes, of the whole or of a step. The log has the last word of each count alone.
#[tokio::test]
async fn how_far_restic_is_where_it_writes_no_json() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, [main, copy], _) = plan_with_a_copy(dir.path()).await;
    let waits = dir.path().join("counts-wait");
    // What is told while it counts something, a quarter of it after twenty seconds, and the log once it is over.
    let told_of = async |kind: &str, params: Value, what: &str| {
        std::fs::write(&waits, what).unwrap();
        let op = engine.submit(kind, &main, Some(&main), "manual", params).await.unwrap();
        let progress = || {
            let mut progress = op.public()["progress"].clone();
            // What the last backup held, that a backup has beside it.
            progress.as_object_mut().unwrap().remove("estimate_files");
            progress
        };
        until(|| progress()["count"]["what"] == what.replace(' ', "_") && progress()["percent_done"].is_number()).await;
        let progress = progress();
        std::fs::remove_file(&waits).unwrap();
        let (status, told) = soon(&op).await;
        assert_eq!(status, SUCCESS, "{told}");
        assert!(
            told["progress"]["count"].is_null() && told["progress"]["percent_done"].is_null(),
            "{told}"
        );
        let log: Vec<String> = told["log"]
            .as_array()
            .unwrap()
            .iter()
            .map(|line| line.as_str().unwrap().to_string())
            .collect();
        assert!(
            !log.iter()
                .any(|line| line.contains("[0:00]") || line.contains("[0:20]") || line.contains("skipping")),
            "{log:?}"
        );
        // One count for each snapshot that is copied, and the last line of each.
        let counts = log.iter().filter(|line| line.contains("copy started")).count().max(1);
        let last = |line: &&String| line.starts_with("[0:21] 100.00%") && line.ends_with(what);
        assert_eq!(log.iter().filter(last).count(), counts, "{log:?}");
        progress
    };
    let counted = |what: &str, total: u64, left: &str, seconds: u64| {
        let count = json!({"what": what, "done": total / 4, "total": total});
        json!({"count": count, "percent_done": 0.25, left: seconds})
    };
    let subset = |share: &str| {
        engine.store.edit_config(|config| {
            let repo = config.repos.iter_mut().find(|repo| repo.id == main).unwrap();
            repo.check_subset = share.into();
        });
    };

    // A check that reads no data has one count; one that does has two, and the data comes last.
    subset("");
    assert_eq!(
        told_of(CHECK, Value::Null, "snapshots").await,
        counted("snapshots", 8, "seconds_remaining", 60)
    );
    subset("5%");
    assert_eq!(
        told_of(CHECK, Value::Null, "snapshots").await,
        counted("snapshots", 8, "step_seconds_remaining", 60)
    );
    assert_eq!(
        told_of(CHECK, Value::Null, "packs").await,
        counted("packs", 40, "seconds_remaining", 60)
    );
    // Between the two nothing is known: what the first one came to does not stay.
    std::fs::write(&waits, "read all data").unwrap();
    let op = engine.submit(CHECK, &main, None, "manual", Value::Null).await.unwrap();
    until(|| op.with_log()["log"].to_string().contains("read all data")).await;
    let between = op.public()["progress"].clone();
    std::fs::remove_file(&waits).unwrap();
    assert_eq!(between, json!({}));
    assert_eq!(soon(&op).await.0, SUCCESS);
    // A prune has some, and so may have what is typed in the console. What is written there takes a little longer than what
    // was counted: some of it waits.
    assert_eq!(
        told_of(PRUNE, Value::Null, "packs repacked").await,
        counted("packs_repacked", 48, "step_seconds_remaining", 67)
    );
    let typed = json!({"args": ["check"]});
    assert_eq!(
        told_of(COMMAND, typed, "snapshots").await,
        counted("snapshots", 8, "step_seconds_remaining", 60)
    );

    // A copy says how many bytes there are to copy. Of the snapshot just made alone, that is all there is; one that lacks
    // others too has more to come.
    let mut copied = counted("packs_copied", 40, "seconds_remaining", 68);
    for (key, value) in [
        ("phase", json!("replicas")),
        ("bytes_done", json!(2 << 20)),
        ("estimate_bytes", json!(8 << 20)),
        ("bytes_per_second", json!((8 << 20) / 80)),
    ] {
        copied[key] = value;
    }
    assert_eq!(told_of(BACKUP, Value::Null, "packs copied").await, copied);
    crate::copies::begun_again(&engine.history, &copy).unwrap();
    let left = copied.as_object_mut().unwrap().remove("seconds_remaining").unwrap();
    copied["step_seconds_remaining"] = left;
    assert_eq!(told_of(BACKUP, Value::Null, "packs copied").await, copied);
    // With another copy to come it is not all either, though this one lacks no other snapshot.
    let third = local_storage(&engine.store, dir.path(), "third").await;
    let mut document = serde_json::to_value(engine.store.config().plan(&main).unwrap()).unwrap();
    document["replicas"]
        .as_array_mut()
        .unwrap()
        .push(json!({"storage": third, "path": "third"}));
    let plan = engine.store.save_plan(Some(&main), &document).await.unwrap();
    let (added, never) = (plan.replicas[1].id.clone(), CancellationToken::new());
    let target = engine
        .store
        .target(engine.store.config().repo(&added).unwrap(), None)
        .unwrap();
    let made = engine
        .restic
        .run(&target, &["init".to_string()], None, None, None, false, &never)
        .await;
    assert_eq!(made.unwrap().exit_code, 0);
    assert_eq!(told_of(BACKUP, Value::Null, "packs copied").await, copied);
    // Once all of them are read a copy is not at its end, for the last ones are being written; a check is.
    for (kind, what, share) in [(BACKUP, "packs copied", Value::Null), (CHECK, "snapshots", json!(1.0))] {
        std::fs::write(&waits, format!("all {what}")).unwrap();
        let op = engine.submit(kind, &main, Some(&main), "manual", Value::Null).await.unwrap();
        let progress = || op.public()["progress"].clone();
        let all = |count: &Value| count["done"].is_number() && count["done"] == count["total"];
        until(|| all(&progress()["count"])).await;
        let told = progress();
        std::fs::remove_file(&waits).unwrap();
        assert_eq!(told["percent_done"], share, "{told}");
        assert!(kind == CHECK || told["bytes_done"] == told["estimate_bytes"], "{told}");
        assert_eq!(soon(&op).await.0, SUCCESS);
    }
}

/// The disk of a copy is pulled out in the middle: the backup says so, and goes on once it is back; when it does not
/// come back it ends by itself, and says that the copy was not made.
#[tokio::test]
async fn a_disk_pulled_out_in_the_middle_of_a_copy() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, [repo, copy], _) = plan_with_a_copy(dir.path()).await;
    let paths = crate::disks::tests::paths_in(dir.path());
    engine.set_disks(Arc::new(crate::disks::Watch::new(paths.clone())));
    let store = &engine.store;
    let far = store.config().repo(&copy).unwrap().storage.clone();
    let mut document = serde_json::to_value(store.config().storage(&far).unwrap()).unwrap();
    document["disk_uuid"] = json!("2f6c1b2e-9a7d");
    let at = document["location"].as_str().unwrap().to_string();
    store.save_storage(Some(&far), &document).await.unwrap();
    // Another one is always there, as that of the system: with none at all it would be a container.
    crate::disks::tests::usb(&paths, "sda1", 1, "0a1b2c3d");
    let plug = || crate::disks::tests::usb(&paths, "sdb1", 17, "2f6c1b2e-9a7d");
    plug();
    std::fs::write(&paths.mountinfo, format!("81 1 8:17 / {at} rw - ext4 /dev/sdb1 rw\n")).unwrap();
    let copying = dir.path().join("copy-waits");
    let out = |op: &Operation| lock(&op.state).extra.get(DISK_OUT).cloned();
    for back in [true, false] {
        std::fs::write(&copying, "").unwrap();
        let op = engine
            .submit(BACKUP, &repo, Some(&repo), "schedule", Value::Null)
            .await
            .unwrap();
        until(|| lock(&op.state).phase == "replicas").await;
        assert_eq!(engine.at_work_on(&far).len(), 1);
        // One that waits for its hour, perhaps for long, writes nothing meanwhile.
        lock(&op.state).extra.insert("starts_at".into(), json!(1));
        assert!(engine.at_work_on(&far).is_empty());
        lock(&op.state).extra.remove("starts_at");
        crate::disks::tests::unplug(&paths, "sdb1", 17);
        until(|| out(&op).is_some()).await;
        let told = out(&op).unwrap();
        let left = told["until"].as_f64().unwrap() - history::now();
        assert!(
            told["storage"] == "far" && left > 0.0 && left <= DISK_BACK.as_secs_f64(),
            "{told}"
        );
        if back {
            // It is given its time.
            tokio::time::sleep(DISK_BACK / 3).await;
            assert!(out(&op).is_some());
            plug();
            until(|| out(&op).is_none()).await;
            std::fs::remove_file(&copying).unwrap();
        }
        let (status, told) = soon(&op).await;
        let log = told["log"].to_string();
        let made = &told["summary"]["replicas"][0];
        let whole = crate::copies::whole(&engine.history, &repo, &copy);
        if back {
            assert!(
                status == SUCCESS && log.matches("far: its disk is back").count() == 1,
                "{told}"
            );
            assert_eq!((made, whole), (&json!({"repo": copy, "ok": true}), true));
        } else {
            assert!(status == WARNING && log.contains("far: its disk did not come back"), "{told}");
            assert_eq!(told["error_code"], "copy_unplugged");
            assert_eq!(made, &json!({"repo": copy, "ok": false, "code": "disk_unplugged"}));
            assert!(!whole && out(&op).is_none());
        }
        assert!(engine.at_work_on(&far).is_empty());
    }
}

/// Restic gives up before QuickRest does: the reason is the same, and the next copy does not say that it waits for a disk.
#[tokio::test]
async fn a_copy_that_fails_while_its_disk_is_out() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, [repo, copy], _) = plan_with_a_copy(dir.path()).await;
    let paths = crate::disks::tests::paths_in(dir.path());
    engine.set_disks(Arc::new(crate::disks::Watch::new(paths.clone())));
    let store = &engine.store;
    let far = store.config().repo(&copy).unwrap().storage.clone();
    let mut document = serde_json::to_value(store.config().storage(&far).unwrap()).unwrap();
    document["disk_uuid"] = json!("2f6c1b2e-9a7d");
    let at = document["location"].as_str().unwrap().to_string();
    store.save_storage(Some(&far), &document).await.unwrap();
    crate::disks::tests::usb(&paths, "sda1", 1, "0a1b2c3d");
    crate::disks::tests::usb(&paths, "sdb1", 17, "2f6c1b2e-9a7d");
    std::fs::write(&paths.mountinfo, format!("81 1 8:17 / {at} rw - ext4 /dev/sdb1 rw\n")).unwrap();
    let copying = dir.path().join("copy-waits");
    std::fs::write(&copying, "").unwrap();
    let op = engine
        .submit(BACKUP, &repo, Some(&repo), "schedule", Value::Null)
        .await
        .unwrap();
    until(|| lock(&op.state).phase == "replicas").await;
    // Gone with all that is on it, as it is for restic.
    std::fs::rename(&at, format!("{at}-gone")).unwrap();
    crate::disks::tests::unplug(&paths, "sdb1", 17);
    until(|| lock(&op.state).extra.contains_key(DISK_OUT)).await;
    std::fs::remove_file(&copying).unwrap();
    let (status, told) = soon(&op).await;
    assert_eq!(
        (status.as_str(), &told["error_code"]),
        (WARNING, &json!("copy_unplugged")),
        "{told}"
    );
    assert_eq!(told["summary"]["replicas"][0]["code"], "disk_unplugged");
    assert!(!told["log"].to_string().contains("did not come back"), "{told}");
    // Told for as long as the copy is made: the one after it, somewhere else, waits for no disk.
    let looks = tokio::time::timeout(DISK_BACK / 3, engine.pulled_out(&op, &copy)).await;
    let log = op.with_log()["log"].to_string();
    assert!(
        looks.is_err() && log.matches("far: its disk was unplugged").count() == 2,
        "{log}"
    );
    assert!(!lock(&op.state).extra.contains_key(DISK_OUT));
    // That of the plan's own repository, on another disk, is still told.
    lock(&op.state)
        .extra
        .insert(DISK_OUT.into(), json!({"storage": "disk", "until": 1}));
    op.waits_no_more("far");
    assert!(lock(&op.state).extra.contains_key(DISK_OUT));
}

/// The server of a share goes off in the middle of an operation that works with it, the files of a backup, its
/// repository, or where a restore writes: it says so, and goes on once that is back; when it is not back in time it
/// ends by itself, and says which folder does not answer. Another share means nothing to it, nor one that it waits
/// beside.
#[tokio::test]
async fn a_share_goes_off_in_the_middle() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, repo, plan) = setup(dir.path()).await;
    let paths = crate::disks::tests::paths_in(dir.path());
    let top = std::fs::canonicalize(dir.path()).unwrap();
    let at = |name: &str| top.join(name).to_string_lossy().into_owned();
    for name in ["data/nas/films", "inplace/nas", "other"] {
        std::fs::create_dir_all(at(name)).unwrap();
    }
    std::fs::write(at("data/nas/films/a.mkv"), "x").unwrap();
    let (nas, disk, out, other) = (at("data/nas"), at("repos/disk"), at("inplace/nas"), at("other"));
    let shares = [&nas, &disk, &out, &other].map(|folder| (folder.as_str(), "nfs4", "nas.lan:/x"));
    std::fs::write(&paths.mountinfo, mounted_now(&shares)).unwrap();
    engine.set_disks(Arc::new(crate::disks::Watch::new(paths)));
    let store = &engine.store;
    let mut document = serde_json::to_value(store.config().plan(&plan).unwrap()).unwrap();
    (document["paths"], document["retries"]) = (json!([at("data")]), json!(3));
    store.save_plan(Some(&plan), &document).await.unwrap();
    assert_eq!(run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await.status(), SUCCESS);
    let told = |op: &Operation| lock(&op.state).extra.get(SHARE_OUT).cloned();
    let held = |kind: &str| dir.path().join(format!("{kind}-waits"));
    let restore = json!({"snapshot": "latest", "paths": [at("data")], "into": "folder", "folder": out, "existing": "keep"});
    let main = format!("{disk}/main");
    for (kind, params, folder) in [
        (BACKUP, Value::Null, &nas),
        (BACKUP, Value::Null, &main),
        (RESTORE, restore, &out),
    ] {
        for back in [true, false] {
            std::fs::write(held(kind), "").unwrap();
            let of = (kind == BACKUP).then_some(plan.as_str());
            let op = engine.submit(kind, &repo, of, "schedule", params.clone()).await.unwrap();
            until(|| !lock(&op.state).folders.is_empty()).await;
            let _apart = crate::alive::tests::Silence::of(&top.join("other"));
            let silence = crate::alive::tests::Silence::of(std::path::Path::new(folder));
            until(|| told(&op).is_some()).await;
            let waits = told(&op).unwrap();
            let left = waits["until"].as_f64().unwrap() - history::now();
            assert!(
                waits["folder"] == **folder && left > 0.0 && left <= DISK_BACK.as_secs_f64(),
                "{waits}"
            );
            if back {
                tokio::time::sleep(DISK_BACK / 3).await;
                assert!(told(&op).is_some(), "it is given its time");
                drop(silence);
                until(|| told(&op).is_none()).await;
                std::fs::remove_file(held(kind)).unwrap();
                let (status, ended) = soon(&op).await;
                assert_eq!(status, SUCCESS, "{kind}: {ended}");
                assert!(
                    ended["log"].to_string().contains(&format!("{folder} answers again")),
                    "{ended}"
                );
                continue;
            }
            let (status, ended) = soon(&op).await;
            assert_eq!(
                (status.as_str(), &ended["error_code"]),
                (FAILED, &json!("folder_silent")),
                "{kind}: {ended}"
            );
            assert_eq!(
                (&ended["error"], &ended["attempt"]),
                (&json!(not_answering(folder)), &json!(1))
            );
            assert!(told(&op).is_none() && lock(&op.state).folders.is_empty());
            drop(silence);
        }
        std::fs::remove_file(held(kind)).unwrap();
    }
    // Somebody stops it while it says so, and to stop takes long: it was cancelled.
    let slowly = dir.path().join("stops-slowly");
    std::fs::write(&slowly, (DISK_BACK * 3 / 2).as_secs_f64().to_string()).unwrap();
    std::fs::write(held(BACKUP), "").unwrap();
    let op = engine
        .submit(BACKUP, &repo, Some(&plan), "schedule", Value::Null)
        .await
        .unwrap();
    until(|| !lock(&op.state).folders.is_empty()).await;
    let silence = crate::alive::tests::Silence::of(std::path::Path::new(&main));
    until(|| told(&op).is_some()).await;
    engine.cancel(op.id).await;
    assert_eq!(
        (op.status().as_str(), op.error_code()),
        (CANCELLED, Some("cancelled".into())),
        "{}",
        op.with_log()
    );
    drop(silence);
    std::fs::remove_file(held(BACKUP)).unwrap();
    std::fs::remove_file(&slowly).unwrap();
    // Nor is one ended while a command of its plan is at work, which has no need of that share: it is back in time.
    let hooks = dir.path().join("hooks");
    std::fs::set_permissions(&hooks, std::fs::Permissions::from_mode(0o755)).unwrap();
    let lasts = STANDS_STILL + DISK_BACK * 2;
    program(&hooks.join("slow.sh"), &format!("#!/bin/sh\nsleep {}\n", lasts.as_secs_f64()));
    document["hooks"] = json!({"before": "slow.sh"});
    store.save_plan(Some(&plan), &document).await.unwrap();
    let op = engine
        .submit(BACKUP, &repo, Some(&plan), "schedule", Value::Null)
        .await
        .unwrap();
    until(|| lock(&op.state).phase == "before_hook").await;
    let silence = crate::alive::tests::Silence::of(std::path::Path::new(&main));
    tokio::time::sleep(STANDS_STILL + DISK_BACK * 3 / 2).await;
    assert!(told(&op).is_none() && op.status() == RUNNING, "{}", op.with_log());
    drop(silence);
    let (status, ended) = soon(&op).await;
    assert_eq!(status, SUCCESS, "{ended}");
    document["hooks"] = json!({});
    store.save_plan(Some(&plan), &document).await.unwrap();
    // One that waits, for its next try as here, does not hang there: it is not ended for that.
    let op = engine
        .submit(BACKUP, &repo, Some(&plan), "schedule", Value::Null)
        .await
        .unwrap();
    let silence = crate::alive::tests::Silence::of(std::path::Path::new(&main));
    until(|| lock(&op.state).progress.contains_key("retry_at")).await;
    tokio::time::sleep(DISK_BACK + DISK_BACK / 2).await;
    assert!(told(&op).is_none() && lock(&op.state).progress.contains_key("retry_at"));
    engine.cancel(op.id).await;
    drop(silence);
}

/// So it does when it goes off while a restore that keeps what is there looks at that, before it writes anything.
#[tokio::test]
async fn a_share_goes_off_before_a_restore_writes() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, repo, plan) = setup(dir.path()).await;
    let paths = crate::disks::tests::paths_in(dir.path());
    let top = std::fs::canonicalize(dir.path()).unwrap();
    let (out, docs) = (top.join("inplace/nas"), top.join("data/docs"));
    // Something of it is there.
    let there = out.join(docs.strip_prefix("/").unwrap());
    std::fs::create_dir_all(&there).unwrap();
    let share = (out.to_str().unwrap(), "nfs4", "nas.lan:/x");
    std::fs::write(&paths.mountinfo, mounted_now(&[share])).unwrap();
    engine.set_disks(Arc::new(crate::disks::Watch::new(paths)));
    let mut document = serde_json::to_value(engine.store.config().plan(&plan).unwrap()).unwrap();
    document["paths"] = json!([docs]);
    engine.store.save_plan(Some(&plan), &document).await.unwrap();
    assert_eq!(run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await.status(), SUCCESS);
    let waits = dir.path().join("ls-waits");
    std::fs::write(&waits, "").unwrap();
    let back = json!({"snapshot": "latest", "paths": [docs], "into": "folder", "folder": out, "existing": "keep"});
    let op = engine.submit(RESTORE, &repo, None, "manual", back).await.unwrap();
    until(|| !lock(&op.state).folders.is_empty()).await;
    assert!(!there.join("a.txt").exists());
    let silence = crate::alive::tests::Silence::of(&out);
    until(|| lock(&op.state).extra.contains_key(SHARE_OUT)).await;
    drop(silence);
    std::fs::remove_file(&waits).unwrap();
    let (status, told) = soon(&op).await;
    assert_eq!((status.as_str(), there.join("a.txt").exists()), (SUCCESS, true), "{told}");
}

/// One that goes forward all the same is left alone, for as long as it does: restic has read already what is on that
/// share, or is not there yet. Only once it stands still does it say what it waits for, and its log says it once; where it
/// did so before, for another reason, that time does not count. When the files are read nobody says that the share
/// answers again.
#[tokio::test]
async fn a_share_goes_off_while_the_rest_goes_on() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, repo, plan) = setup(dir.path()).await;
    let paths = crate::disks::tests::paths_in(dir.path());
    let top = std::fs::canonicalize(dir.path()).unwrap();
    let (nas, disk) = (top.join("data/nas"), top.join("repos/disk"));
    std::fs::create_dir_all(&nas).unwrap();
    std::fs::write(nas.join("a.mkv"), "x").unwrap();
    let shares = [&nas, &disk].map(|folder| (folder.to_str().unwrap(), "nfs4", "nas.lan:/x"));
    std::fs::write(&paths.mountinfo, mounted_now(&shares)).unwrap();
    engine.set_disks(Arc::new(crate::disks::Watch::new(paths)));
    let store = &engine.store;
    let mut document = serde_json::to_value(store.config().plan(&plan).unwrap()).unwrap();
    document["paths"] = json!([dir.path().join("data")]);
    store.save_plan(Some(&plan), &document).await.unwrap();
    let held = |command: &str| dir.path().join(format!("{command}-waits"));
    for command in ["backup", "forget"] {
        std::fs::write(held(command), "").unwrap();
    }
    let op = engine
        .submit(BACKUP, &repo, Some(&plan), "schedule", Value::Null)
        .await
        .unwrap();
    let told = || lock(&op.state).extra.contains_key(SHARE_OUT);
    let left = || lock(&op.state).extra[SHARE_OUT]["until"].as_f64().unwrap() - history::now();
    let said = |words: &str| op.with_log()["log"].to_string().matches(words).count();
    let seconds = std::cell::Cell::new(0);
    // What restic says: its clock goes on, whatever else does.
    let is_at = |bytes: u64| {
        seconds.set(seconds.get() + 1);
        let progress = json!({"bytes_done": bytes, "total_bytes": 9, "seconds_elapsed": seconds.get()});
        op.progress(progress.as_object().unwrap().clone());
    };
    until(|| !lock(&op.state).folders.is_empty()).await;
    // Which folders it works with is by what it is at: those that it reads, its repository, or none.
    let main = disk.join("main").to_string_lossy().into_owned();
    let counts = |phase: &str| {
        op.phase(phase);
        op.works_with(Some(&main))
    };
    let read = counts("download");
    assert_eq!((counts("before_hook"), counts("waits_plan")), (Vec::new(), Vec::new()));
    assert_eq!(counts("backup"), [read.clone(), vec![main.clone()]].concat());
    assert!(read.contains(&nas.to_string_lossy().into_owned()) && !read.contains(&main));
    // Meanwhile the share is asked, and the disk of this machine is not.
    let looks = || [&nas, &dir.path().join("data")].map(|folder| crate::alive::tests::looks_at(folder));
    let [far, near] = looks();
    tokio::time::sleep(STANDS_STILL + DISK_BACK).await;
    assert!(looks()[0] > far && looks()[1] == near, "{:?}", looks());
    let silence = crate::alive::tests::Silence::of(&nas);
    until(told).await;
    assert!(left() > DISK_BACK.as_secs_f64() / 2.0);
    let mut bytes = 0;
    for _ in 0..2 {
        let stands = || {
            is_at(bytes);
            told()
        };
        until(stands).await;
        bytes += 1;
        is_at(bytes);
        until(|| !told()).await;
        let (begun, mut looks, mut waits) = (std::time::Instant::now(), 0, 0);
        while begun.elapsed() < (STANDS_STILL + DISK_BACK) * 2 {
            // Some looks apart, as a slow server takes it.
            bytes += 1;
            is_at(bytes);
            tokio::time::sleep(STANDS_STILL / 4).await;
            assert_eq!(op.status(), RUNNING, "{}", op.with_log());
            (looks, waits) = (looks + 1, waits + u32::from(told()));
        }
        // Not never: this machine may stand still too.
        assert!(waits * 5 < looks, "{waits} of {looks}");
        assert_eq!(said("does not answer"), 1);
    }
    // Another one goes off, and the first is back: it waits for the other then, and for as long as for any.
    until(told).await;
    tokio::time::sleep(DISK_BACK * 2 / 3).await;
    let other = crate::alive::tests::Silence::of(&disk);
    drop(silence);
    until(|| {
        lock(&op.state)
            .extra
            .get(SHARE_OUT)
            .is_some_and(|out| out["folder"] == json!(disk.join("main")))
    })
    .await;
    assert!(left() > DISK_BACK.as_secs_f64() / 2.0);
    drop(other);
    until(|| !told()).await;
    assert_eq!(said("answers again"), 2);
    let silence = crate::alive::tests::Silence::of(&nas);
    until(told).await;
    std::fs::remove_file(held("backup")).unwrap();
    until(|| lock(&op.state).phase == "retention").await;
    tokio::time::sleep(DISK_LOOK * 10 + crate::alive::BRIEF).await;
    std::fs::remove_file(held("forget")).unwrap();
    let (status, ended) = soon(&op).await;
    assert_eq!((status.as_str(), said("answers again")), (SUCCESS, 2), "{ended}");
    drop(silence);
}

/// It goes off while a copy is made to it: the backup is good, and says why the copy is not there. One that somebody stops
/// meanwhile was cancelled, however long it takes to stop.
#[tokio::test]
async fn a_share_goes_off_while_a_copy_is_made() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, [repo, copy], _) = plan_with_a_copy(dir.path()).await;
    let paths = crate::disks::tests::paths_in(dir.path());
    let place = engine.store.config().repo(&copy).unwrap().url.clone();
    let far = std::path::Path::new(&place).parent().unwrap().to_path_buf();
    std::fs::write(
        &paths.mountinfo,
        mounted_now(&[(far.to_str().unwrap(), "nfs4", "nas.lan:/x")]),
    )
    .unwrap();
    engine.set_disks(Arc::new(crate::disks::Watch::new(paths)));
    let held = dir.path().join("copy-waits");
    for stopped in [false, true] {
        std::fs::write(&held, "").unwrap();
        if stopped {
            let slowly = (DISK_BACK * 3 / 2).as_secs_f64().to_string();
            std::fs::write(dir.path().join("stops-slowly"), slowly).unwrap();
        }
        let op = engine.submit(BACKUP, &repo, Some(&repo), "schedule", Value::Null).await;
        let op = op.unwrap();
        until(|| lock(&op.state).places.len() == 2).await;
        tokio::time::sleep(crate::alive::PATIENT).await;
        let silence = crate::alive::tests::Silence::of(&far);
        until(|| {
            lock(&op.state)
                .extra
                .get(SHARE_OUT)
                .is_some_and(|out| out["folder"] == json!(place))
        })
        .await;
        if stopped {
            engine.cancel(op.id).await;
            assert_eq!(op.status(), CANCELLED, "{}", op.with_log());
        } else {
            let (status, told) = soon(&op).await;
            assert_eq!(
                (status.as_str(), &told["error_code"], &told["error"]),
                (WARNING, &json!("replica_failed"), &json!(not_answering(&place))),
                "{told}"
            );
            assert_eq!(told["summary"]["replicas"][0]["code"], "folder_silent");
        }
        drop(silence);
    }
}

/// The same of the disk that a plan backs up to: it fails, with why, and the hook after a failure starts again what the
/// one before had stopped.
#[tokio::test]
async fn the_disk_of_the_repository_pulled_out_in_the_middle() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, repo, plan) = setup(dir.path()).await;
    let paths = crate::disks::tests::paths_in(dir.path());
    engine.set_disks(Arc::new(crate::disks::Watch::new(paths.clone())));
    let store = &engine.store;
    let storage = store.config().repo(&repo).unwrap().storage.clone();
    let mut document = serde_json::to_value(store.config().storage(&storage).unwrap()).unwrap();
    document["disk_uuid"] = json!("2f6c1b2e-9a7d");
    let at = document["location"].as_str().unwrap().to_string();
    store.save_storage(Some(&storage), &document).await.unwrap();
    crate::disks::tests::usb(&paths, "sda1", 1, "0a1b2c3d");
    crate::disks::tests::usb(&paths, "sdb1", 17, "2f6c1b2e-9a7d");
    std::fs::write(&paths.mountinfo, format!("81 1 8:17 / {at} rw - ext4 /dev/sdb1 rw\n")).unwrap();
    let (hooks, noted) = (dir.path().join("hooks"), dir.path().join("hooks.log"));
    std::fs::set_permissions(&hooks, std::fs::Permissions::from_mode(0o755)).unwrap();
    let note = format!(
        "#!/bin/sh\necho \"$QUICKREST_EVENT $QUICKREST_ERROR\" >> {}\n",
        noted.display()
    );
    program(&hooks.join("note.sh"), &note);
    let mut document = serde_json::to_value(store.config().plan(&plan).unwrap()).unwrap();
    document["hooks"] = json!({"before": "note.sh", "failure": "note.sh"});
    store.save_plan(Some(&plan), &document).await.unwrap();
    std::fs::write(dir.path().join("backup-slow"), "30").unwrap();
    let op = engine
        .submit(BACKUP, &repo, Some(&plan), "schedule", Value::Null)
        .await
        .unwrap();
    until(|| !lock(&op.state).progress.is_empty()).await;
    crate::disks::tests::unplug(&paths, "sdb1", 17);
    let (status, told) = soon(&op).await;
    assert_eq!(
        (status.as_str(), &told["error_code"]),
        (FAILED, &json!("disk_unplugged")),
        "{told}"
    );
    assert!(told["log"].to_string().contains("its disk did not come back"), "{told}");
    let name = store.config().storage(&storage).unwrap().name.clone();
    let noted = std::fs::read_to_string(&noted).unwrap();
    assert_eq!(noted, format!("before \nfailure {name}\n"));
}

/// The hour of a restore test comes while the first copy is made, for days perhaps: there is nothing to test in
/// it yet, and that is no failure. Once a copy was made, an empty repository is one.
#[tokio::test]
async fn a_restore_test_waits_for_the_first_copy() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, [repo, copy], _) = plan_with_a_copy(dir.path()).await;
    let far = dir.path().join("repos/far/copy/repo.json");
    let empty = || {
        let mut kept: Value = serde_json::from_str(&std::fs::read_to_string(&far).unwrap()).unwrap();
        kept["snapshots"] = json!([]);
        std::fs::write(&far, kept.to_string()).unwrap();
    };
    let test = async |repo: &str| {
        let op = engine.submit(VERIFY, repo, None, "schedule", Value::Null).await.unwrap();
        (soon(&op).await.0, op.error_code().unwrap_or_default())
    };
    empty();
    assert_eq!(test(&copy).await, (FAILED.into(), "no_snapshot".into()));
    // As if none had been made.
    let made = engine.history.list(&crate::history::Filter::default(), None, 100).unwrap();
    let ids: Vec<i64> = made.iter().map(|old| old.id).collect();
    engine.history.remove(&ids).unwrap();
    let copying = dir.path().join("copy-waits");
    std::fs::write(&copying, "").unwrap();
    let first = engine
        .submit(BACKUP, &repo, Some(&repo), "schedule", Value::Null)
        .await
        .unwrap();
    while lock(&first.state).phase != "replicas" {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(test(&copy).await.0, CANCELLED);
    assert_eq!(test(&repo).await.0, SUCCESS);
    std::fs::remove_file(&copying).unwrap();
    assert_eq!(soon(&first).await.0, SUCCESS);
    assert_eq!(test(&copy).await.0, SUCCESS);
    empty();
    assert_eq!(test(&copy).await.0, FAILED);
}

#[tokio::test]
async fn restore_tests_read_back_and_compare() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, repo, plan) = setup(dir.path()).await;
    // Nothing to test before the first backup: said to who asks, and no failure when it is its hour.
    let op = run(&engine, VERIFY, &repo, None, Value::Null).await;
    assert_eq!(op.error_code().as_deref(), Some("no_snapshot"));
    let op = engine.submit(VERIFY, &repo, None, "schedule", Value::Null).await.unwrap();
    let (status, told) = soon(&op).await;
    assert!(
        status == CANCELLED && told["log"].to_string().contains("no backup to test here yet"),
        "{told}"
    );
    let op = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await;
    assert_eq!(op.status(), SUCCESS, "{:?}", op.with_log());
    let op = run(&engine, VERIFY, &repo, None, Value::Null).await;
    assert_eq!(op.status(), SUCCESS, "{:?}", op.with_log());
    let summary = op.row().summary.unwrap();
    assert_eq!((summary["files"].clone(), summary["compared"].clone()), (json!(1), json!(1)));
    let recorded: Value =
        serde_json::from_str(&engine.history.get_meta(&format!("verified:{repo}")).unwrap().unwrap()).unwrap();
    assert_eq!(recorded["files"], 1);
    // The repository held by another run for a moment: what restic says of it is no part of the file.
    let held = leave_lock_until(&dir.path().join("repos/disk/main"), "dump");
    let op = run(&engine, VERIFY, &repo, None, Value::Null).await;
    assert_eq!(op.status(), SUCCESS, "{:?}", op.with_log());
    assert!(!held.exists());
    // The source changed since: read back, not compared.
    let source = dir.path().join("data/docs/a.txt");
    std::fs::write(&source, "HELLO").unwrap();
    let op = run(&engine, VERIFY, &repo, None, Value::Null).await;
    assert_eq!(op.status(), SUCCESS, "{:?}", op.with_log());
    assert_eq!(op.row().summary.unwrap()["compared"], 0);
    // What the repository gives back differs from the unchanged source: a failure.
    let op = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await;
    assert_eq!(op.status(), SUCCESS);
    let stored = std::fs::read_dir(dir.path().join("repos/disk/main/data"))
        .unwrap()
        .map(|e| e.unwrap().path().join(source.strip_prefix("/").unwrap()))
        .find(|p| p.exists() && std::fs::read_to_string(p).unwrap() == "HELLO")
        .unwrap();
    let times = std::fs::metadata(&stored).unwrap().modified().unwrap();
    std::fs::write(&stored, "HELLx").unwrap();
    std::fs::File::options()
        .write(true)
        .open(&stored)
        .unwrap()
        .set_modified(times)
        .unwrap();
    let op = run(&engine, VERIFY, &repo, None, Value::Null).await;
    assert_eq!(op.error_code().as_deref(), Some("restore_mismatch"), "{:?}", op.with_log());
}

/// A name that is not UTF-8 cannot be asked for one by one: a restore test chooses among the others, and
/// does not take for damaged what it cannot name. With no other it says that nothing was tested.
#[tokio::test]
async fn restore_tests_leave_out_names_that_cannot_be_asked_for() {
    use std::os::unix::ffi::OsStrExt as _;
    let dir = tempfile::tempdir().unwrap();
    let (engine, repo, plan) = setup(dir.path()).await;
    let docs = dir.path().join("data/docs");
    for n in 0..30u8 {
        let name = [b"caf\xe9 ".as_slice(), n.to_string().as_bytes()].concat();
        std::fs::write(docs.join(std::ffi::OsStr::from_bytes(&name)), "x").unwrap();
    }
    let ran = async |kind: &str| run(&engine, kind, &repo, (kind == BACKUP).then_some(plan.as_str()), Value::Null).await;
    assert_eq!(ran(BACKUP).await.status(), SUCCESS);
    let op = ran(VERIFY).await;
    assert_eq!(op.status(), SUCCESS, "{:?}", op.with_log());
    assert_eq!(op.row().summary.unwrap()["files"], 1);
    let verified = || engine.history.get_meta(&format!("verified:{repo}")).unwrap();
    let before = verified();
    std::fs::remove_file(docs.join("a.txt")).unwrap();
    assert_eq!(ran(BACKUP).await.status(), SUCCESS);
    let op = ran(VERIFY).await;
    assert_eq!(
        (op.status().as_str(), op.error_code().as_deref()),
        (WARNING, Some("restore_test_untold"))
    );
    assert_eq!(verified(), before, "nothing was tested");
}

/// Of a large file the start is read back, and compared: a plan of films or of the disks of virtual
/// machines is tested like any other. A snapshot without files proves nothing, and says so.
#[tokio::test]
async fn restore_tests_of_large_files_and_of_none() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, repo, plan) = setup(dir.path()).await;
    let docs = dir.path().join("data/docs");
    std::fs::remove_file(docs.join("a.txt")).unwrap();
    let verified = || engine.history.get_meta(&format!("verified:{repo}")).unwrap();
    let verify = async || run(&engine, VERIFY, &repo, None, Value::Null).await;
    assert_eq!(run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await.status(), SUCCESS);
    let op = verify().await;
    assert_eq!(
        (op.status().as_str(), op.error_code().as_deref()),
        (FAILED, Some("restore_test_empty"))
    );
    assert!(verified().is_none(), "nothing was tested");
    // One over the limit alone, that changes after its start: what is read back is the start.
    let film = docs.join("film.mkv");
    let mut bytes: Vec<u8> = (0..150_000u32).map(|n| (n % 251) as u8).collect();
    std::fs::write(&film, &bytes).unwrap();
    assert_eq!(run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await.status(), SUCCESS);
    // Stopped there: the rest of the file does not come, which may be all of a disk.
    let hangs = dir.path().join("dump-hangs");
    std::fs::write(&hangs, "").unwrap();
    let op = tokio::time::timeout(Duration::from_secs(30), verify())
        .await
        .expect("stopped");
    std::fs::remove_file(&hangs).unwrap();
    assert_eq!(op.status(), SUCCESS, "{:?}", op.with_log());
    let summary = op.row().summary.unwrap();
    assert_eq!((&summary["files"], &summary["compared"]), (&json!(1), &json!(1)));
    let log = op.with_log()["log"].to_string();
    assert!(
        log.contains("Restore test: 1 file read back (of 1 over 0 MiB, the first 0), 1 compared with the source"),
        "{log}"
    );
    assert!(verified().unwrap().contains("\"files\":1"));
    let stored = std::fs::read_dir(dir.path().join("repos/disk/main/data"))
        .unwrap()
        .map(|e| e.unwrap().path().join(film.strip_prefix("/").unwrap()))
        .find(|p| p.exists())
        .unwrap();
    let times = std::fs::metadata(&stored).unwrap().modified().unwrap();
    let store = |bytes: &[u8]| {
        std::fs::write(&stored, bytes).unwrap();
        let file = std::fs::File::options().write(true).open(&stored).unwrap();
        file.set_modified(times).unwrap();
    };
    for (at, code) in [(120_000, None), (39_999, Some("restore_mismatch"))] {
        bytes[at] ^= 1;
        store(&bytes);
        let op = verify().await;
        assert_eq!(op.error_code().as_deref(), code, "changed at {at}");
        let compared = op.row().summary.map(|summary| summary["compared"].clone());
        assert_eq!(compared, code.is_none().then_some(json!(1)), "changed at {at}");
    }
    // Shorter than its size says: not all of it is there.
    std::fs::write(dir.path().join("dump-short"), "1000").unwrap();
    let op = verify().await;
    assert_eq!(op.error_code().as_deref(), Some("restore_mismatch"));
    assert!(
        op.with_log()["error"]
            .to_string()
            .contains("1000 bytes read back, 40000 in the snapshot")
    );
}

#[test]
fn sources_compared_only_when_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let roots = vec![dir.path().join("data").to_string_lossy().into_owned()];
    std::fs::create_dir(dir.path().join("data")).unwrap();
    let file = dir.path().join("data/f");
    std::fs::write(&file, "abc").unwrap();
    let stamp = crate::clock::rfc3339_nanos(std::fs::metadata(&file).unwrap().modified().unwrap());
    let path = file.to_string_lossy().into_owned();
    let hash = unchanged_source_hash(&path, &roots, 3, &stamp, None).unwrap();
    assert_eq!(
        hex::encode(hash),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    // The start of it: "ab".
    let start = unchanged_source_hash(&path, &roots, 3, &stamp, Some(2)).unwrap();
    assert_eq!(start.as_slice(), <sha2::Sha256 as sha2::Digest>::digest(b"ab").as_slice());
    assert!(unchanged_source_hash(&path, &roots, 4, &stamp, None).is_none());
    assert!(unchanged_source_hash(&path, &roots, 3, "2001-01-01T00:00:00Z", None).is_none());
    assert!(unchanged_source_hash(&path, &roots, 3, "yesterday", None).is_none());
    assert!(unchanged_source_hash(&path, &["/elsewhere".to_string()], 3, &stamp, None).is_none());
    let link = dir.path().join("data/link");
    std::os::unix::fs::symlink(&file, &link).unwrap();
    assert!(unchanged_source_hash(&link.to_string_lossy(), &roots, 3, &stamp, None).is_none());
}

#[test]
fn estimates() {
    let summary = json!({"total_files_processed": 4, "total_bytes_processed": 90});
    assert_eq!(
        Value::Object(estimate_of_summary(&summary).unwrap()),
        json!({"estimate_files": 4, "estimate_bytes": 90})
    );
    assert!(estimate_of_summary(&json!({"total_files_processed": 4})).is_none());
    // A scan that went further than the last estimate wins; one that did not, loses.
    let further = json!({"total_files": 9, "total_bytes": 200, "estimate_files": 4, "estimate_bytes": 90});
    assert_eq!(estimate_of_progress(&further).unwrap()["estimate_bytes"], 200);
    let early = json!({"total_files": 1, "total_bytes": 10, "estimate_files": 4, "estimate_bytes": 90});
    assert_eq!(estimate_of_progress(&early).unwrap()["estimate_bytes"], 90);
    assert!(estimate_of_progress(&json!({})).is_none());
}

#[test]
fn progress_fields() {
    let progress = progress_of(&json!({"percent_done": 0.5, "total_files": "x", "current_files": ["/a/b"]}));
    assert_eq!(Value::Object(progress), json!({"percent_done": 0.5, "current": "/a/b"}));
    assert_eq!(OpError::Cancelled.code(), "cancelled");
    assert_eq!(OpError::Cancelled.text(), "cancelled");
    assert_eq!(OpError::from(ResticError::cancelled()), OpError::Cancelled);
}

/// A file prepared for download that is not finished leaves nothing: stopped, broken off, or with no room for
/// it; and those that are ready are in no backup.
#[tokio::test]
async fn what_is_prepared_for_download() {
    let dir = tempfile::tempdir().unwrap();
    let (first, repo, plan) = setup(dir.path()).await;
    let (restic, commands) = fake_restic(dir.path());
    let (store, logs) = (Arc::clone(&first.store), LogBuffer::new(1000, false));
    let engine = Engine::new(store, Arc::new(restic), logs, "testhost", dir.path().join("tmp"), false);
    let folder = dir.path().join("data/own/downloads");
    engine.set_archives(Arc::new(crate::archives::Archives::new(folder.clone())));
    let made = run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await;
    let snapshot = made.row().summary.unwrap()["snapshot_id"].as_str().unwrap().to_string();
    let docs = dir.path().join("data/docs");
    let asked =
        |path: &std::path::Path, archive: &str| json!({"snapshot": snapshot, "path": path, "archive": archive, "by": "ann"});
    let left = || {
        let names = std::fs::read_dir(&folder).unwrap().flatten();
        let names = names.map(|entry| entry.file_name().to_string_lossy().into_owned());
        names.filter(|name| !name.starts_with('.')).count()
    };
    // Stopped while restic writes.
    std::fs::write(dir.path().join("dump-hangs"), "").unwrap();
    let op = engine
        .submit(ARCHIVE, &repo, None, "manual", asked(&docs, "tar"))
        .await
        .unwrap();
    while !op.public()["progress"]["phase"].eq("archive") || left() == 0 {
        assert!(engine.active(op.id).is_some(), "{}", op.with_log());
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    // Another one waits for it: they are written one at a time.
    let next = engine
        .submit(ARCHIVE, &repo, None, "manual", asked(&docs.join("a.txt"), ""))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!((next.status().as_str(), left()), (QUEUED, 1));
    assert_eq!(next.public()["progress"]["phase"], "waits_archive");
    // What removes snapshots does not wait for its end, with the backups of the plan behind: it is left for later.
    let asked_for = std::slice::from_ref(&snapshot);
    engine.deletions.ask(&repo, asked_for, "ann", 0, 0).await.unwrap();
    let due = json!({"snapshots": [snapshot], "delayed": true});
    for (plan, params, words) in [
        (Some(plan.as_str()), Value::Null, "Retention left to the next backup"),
        (None, due, "Not deleted yet"),
    ] {
        let trigger = if plan.is_some() { "manual" } else { "delayed" };
        let forget = engine.submit(FORGET, &repo, plan, trigger, params).await.unwrap();
        let (status, told) = soon(&forget).await;
        assert!(status == SUCCESS && told["log"].to_string().contains(words), "{told}");
    }
    assert_eq!(engine.deletions.list().len(), 1);
    engine.deletions.done(&repo, asked_for).await.unwrap();
    std::fs::remove_file(dir.path().join("dump-hangs")).unwrap();
    assert!(engine.cancel(op.id).await);
    assert_eq!(soon(&op).await.0, CANCELLED);
    let (status, told) = soon(&next).await;
    assert_eq!((status.as_str(), left()), (SUCCESS, 2), "{told}");
    // Asked for again, it is not written again: it is the one that is ready.
    let dumps = || commands.lock().unwrap().iter().filter(|line| line.contains(" dump ")).count();
    let written = dumps();
    let same = run(&engine, ARCHIVE, &repo, None, asked(&docs.join("a.txt"), "")).await;
    let ready = |op: &Operation| op.row().summary.unwrap()["ready"].clone();
    assert_eq!(
        (same.status().as_str(), dumps(), left()),
        (SUCCESS, written, 2),
        "{}",
        same.with_log()
    );
    assert_eq!(ready(&same), ready(&next));
    assert_eq!(same.row().summary.unwrap()["size"], next.row().summary.unwrap()["size"]);
    // Broken off halfway.
    std::fs::write(dir.path().join("dump-breaks"), "").unwrap();
    let op = run(&engine, ARCHIVE, &repo, None, asked(&docs, "zip")).await;
    assert_eq!((op.status().as_str(), left()), (FAILED, 2), "{}", op.with_log());
    assert!(op.with_log()["error"].to_string().contains("the storage went away"));
    std::fs::remove_file(dir.path().join("dump-breaks")).unwrap();
    // More than the disk has: said before anything is written. No more than that: ext4 has no file over 16 TiB.
    let kept = dir.path().join("repos/disk/main/data").join(&snapshot);
    let huge = kept.join(docs.join("a.txt").strip_prefix("/").unwrap());
    let free = paths::free_space(dir.path()).unwrap();
    std::fs::File::create(&huge).unwrap().set_len(free + (1 << 40)).unwrap();
    let op = run(&engine, ARCHIVE, &repo, None, asked(&docs, "tar")).await;
    assert_eq!(
        (op.error_code().as_deref(), left()),
        (Some("archive_no_room"), 2),
        "{}",
        op.with_log()
    );
    std::fs::File::create(&huge).unwrap();
    // How much there is to write is told from the first moment; of a zip, whose size nobody knows, what goes in it.
    std::fs::write(&huge, "some words").unwrap();
    let hangs = [("dump-hangs", ""), ("dump-short", "0")].map(|(name, says)| (dir.path().join(name), says));
    for (file, says) in &hangs {
        std::fs::write(file, says).unwrap();
    }
    for (archive, key, other) in [("tar", "total_bytes", "from_bytes"), ("zip", "from_bytes", "total_bytes")] {
        let asked = asked(&docs, archive);
        let op = engine.submit(ARCHIVE, &repo, None, "manual", asked).await.unwrap();
        for _ in 0..1000 {
            if op.public()["progress"]["bytes_done"].is_number() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let told = op.public()["progress"].clone();
        assert!(told[key].as_u64().is_some_and(|bytes| bytes >= 10), "{archive}: {told}");
        assert!(told[other].is_null() && told["bytes_done"] == 0, "{archive}: {told}");
        assert!(engine.cancel(op.id).await);
        assert_eq!(soon(&op).await.0, CANCELLED);
    }
    for (file, _) in &hangs {
        std::fs::remove_file(file).unwrap();
    }
    // A backup of the folder above leaves them out.
    run(&engine, BACKUP, &repo, Some(&plan), Value::Null).await;
    let excluded = format!("--exclude={}", folder.display());
    let last = commands
        .lock()
        .unwrap()
        .iter()
        .rfind(|line| line.contains("backup --json"))
        .cloned();
    assert!(last.as_ref().is_some_and(|line| line.contains(&excluded)), "{last:?}");
    // Nor does a restore go over them.
    assert!(
        engine
            .in_use()
            .await
            .unwrap()
            .contains(&folder.to_string_lossy().into_owned())
    );
}
