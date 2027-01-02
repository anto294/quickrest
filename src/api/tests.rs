//! Tests, and a client over a Unix socket the gateway's tests use too.
use super::keyring::logins_of_now;
use super::*;
use crate::config::{Roots, Storage};
use crate::containers::{Containers, Here};
use crate::engine::ahead::made_at;
use crate::procs::LogBuffer;
use crate::restic::tests::{fake_restic, leave_lock, leave_lock_until};
use crate::store::tests::{local_storage, plan_on, store_in, store_with};
use http_body_util::{BodyExt, Full};
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use std::path::{Path as FsPath, PathBuf};

/// Send one request over the Unix socket at path: (status, headers, body). The body is "<broken>" when the connection
/// broke before its end, and the status 0 when it did before the answer.
pub async fn call(
    socket: &FsPath,
    method: &str,
    uri: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> (u16, HeaderMap, Vec<u8>) {
    let stream = tokio::net::UnixStream::connect(socket).await.unwrap();
    let (mut sender, connection) = http1::handshake(TokioIo::new(stream)).await.unwrap();
    tokio::spawn(connection);
    let mut request = hyper::Request::builder().method(method).uri(uri).header("host", "core");
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let request = request.body(Full::new(Bytes::from(body.to_string()))).unwrap();
    let Ok(response) = sender.send_request(request).await else {
        return (0, HeaderMap::new(), b"<broken>".to_vec());
    };
    let status = response.status().as_u16();
    let headers = response.headers().clone();
    let body = response
        .into_body()
        .collect()
        .await
        .map_or_else(|_| b"<broken>".to_vec(), |b| b.to_bytes().to_vec());
    (status, headers, body)
}

/// A running core API in dir: its socket, its parts and the stop token.
pub struct Core {
    /// The socket.
    pub socket: PathBuf,
    /// What the handlers use.
    pub parts: Arc<Parts>,
    /// Stops the server.
    pub stop: CancellationToken,
}

/// Start a core API on a store in dir (global key set), with peers.
pub async fn start(dir: &FsPath, peers: Option<Vec<u32>>, protect: bool) -> Core {
    start_with(dir, peers, protect, None).await
}

/// Start a core API as start does, its configuration as code in declared.
pub async fn start_with(dir: &FsPath, peers: Option<Vec<u32>>, protect: bool, declared: Option<PathBuf>) -> Core {
    start_on(store_in(dir), dir, peers, protect, declared).await
}

/// Start a core API as start_with does, on a store in dir with roots of its own.
async fn start_on(store: Store, dir: &FsPath, peers: Option<Vec<u32>>, protect: bool, declared: Option<PathBuf>) -> Core {
    let store = Arc::new(store);
    if store.broken().is_none() {
        store.set_global_key("global-key-123").await.unwrap();
    }
    let (restic, _) = fake_restic(dir);
    let restic = Arc::new(restic);
    let logs = LogBuffer::new(1000, false);
    let engine = Engine::new(
        Arc::clone(&store),
        Arc::clone(&restic),
        Arc::clone(&logs),
        "testhost",
        dir.join("tmp"),
        protect,
    );
    std::fs::create_dir_all(dir.join("staging")).unwrap();
    engine.set_sources(Arc::clone(&store.rclone), dir.join("staging"));
    engine.set_archives(Arc::new(crate::archives::Archives::new(dir.join("downloads"))));
    // The disks of a test: none plugged in, until a test says so (crate::disks::tests).
    let disks = Arc::new(crate::disks::Watch::new(crate::disks::tests::paths_in(dir)));
    engine.set_disks(Arc::clone(&disks));
    let containers = Containers::new(Arc::clone(&store), Arc::clone(&disks), Here::Machine);
    let containers = Arc::new(containers);
    engine.set_containers(Arc::clone(&containers));
    let notifier = Notifier::start(Arc::clone(&store), Arc::clone(&logs));
    let parts = Arc::new(Parts {
        rclone: Arc::clone(&store.rclone),
        history: Arc::clone(&store.history),
        store,
        engine,
        restic,
        logs,
        notifier,
        host: "testhost".into(),
        protect,
        checks: vec![json!({"code": "x", "params": {}})],
        updates: Updates::new(
            &[("UPDATE_URL".to_string(), "http://127.0.0.1:9/none".to_string())]
                .into_iter()
                .collect(),
            Arc::new(History::open(&dir.join("updates.db")).unwrap()),
            FsPath::new("/usr/local/bin/quickrest"),
            dir,
        ),
        config_dir: dir.to_path_buf(),
        started: history::now(),
        declared: Arc::new(crate::declared::Declared::new(declared, crate::declared::Secrets::default())),
        disks,
        containers,
        turns: Turns::default(),
        sign_ins: crate::signin::SignIns::default(),
    });
    let socket = dir.join("core.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let (router, _) = router(Arc::clone(&parts), peers);
    let stop = CancellationToken::new();
    tokio::spawn(serve(listener, router, stop.clone()));
    Core { socket, parts, stop }
}

impl Turns {
    /// Cut a preview and a dry run after less than their time, for a test that waits for it. The
    /// others have the whole of it: on a busy machine what they start, at the lowest priority, may
    /// take long to begin.
    fn shorten(&self, most: Duration) {
        for turn in [&self.preview, &self.dry_run] {
            turn.less.set(most).expect("once for each core");
        }
    }
}

impl Turn {
    /// Wait until somebody has the place.
    async fn taken(&self) {
        let started = Instant::now();
        while self.place.available_permits() > 0 {
            assert!(started.elapsed() < Duration::from_secs(20), "nobody took the place");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

/// The JSON of a body.
fn parsed(body: &[u8]) -> Value {
    serde_json::from_slice(body).unwrap_or(Value::Null)
}

/// Wait until no operation runs.
async fn idle(core: &Core) {
    while core.parts.engine.active_count() > 0 {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[test]
fn numbers_as_python_prints_them() {
    assert_eq!(g15(1.0), "1");
    assert_eq!(g15(0.0), "0");
    assert_eq!(g15(1_700_000_000.5), "1700000000.5");
    assert_eq!(g15(0.1), "0.1");
    assert_eq!(g15(1e20), "1e+20");
    assert_eq!(g15(1.5e-7), "1.5e-07");
    assert_eq!(g15(123_456_789_012_345_678.0), "1.23456789012346e+17");
    assert_eq!(g15(f64::NAN), "NaN");
    assert_eq!(g15(f64::INFINITY), "+Inf");
    assert_eq!(g15(f64::NEG_INFINITY), "-Inf");
    assert_eq!(labels(&[("a", "x\"y\\\n")]), "{a=\"x\\\"y\\\\\\n\"}");
    let names = |plain: &str, own: &str| (plain.to_string(), own.to_string());
    assert_eq!(download_name("/a/b c.txt", ""), names("b_c.txt", "b c.txt"));
    assert_eq!(download_name("/", "zip"), names("snapshot.zip", "snapshot.zip"));
    assert_eq!(download_name("/a/perché.txt", ""), names("perch_.txt", "perché.txt"));
    // A long name keeps its end, which says what the file is.
    let long = format!("{}.pdf", "é".repeat(120));
    assert_eq!(
        download_name(&format!("/a/{long}"), ""),
        names(&format!("{}.pdf", "_".repeat(120)), &long)
    );
    // No other name than the one read: a mark that turns the direction, a line, a drive.
    assert_eq!(
        download_name("/a/x\u{202e}gnp.\nC:\"y", "tar"),
        names("x_gnp._C__y.tar", "x_gnp._C__y.tar")
    );
}

#[test]
fn names_and_globs() {
    for (pattern, name) in [
        ("*doc*", "My Docs.txt"),
        ("*.JPG", "a.jpg"),
        ("?.txt", "a.txt"),
        ("[a-c]x", "Bx"),
        ("[^a]x", "bx"),
        // As Go's filepath.Match: ! is a character in a set, and \ takes the next one.
        ("[!a]x", "ax"),
        ("[!a]x", "!x"),
        ("a\\*b", "a*b"),
        ("a\\b", "ab"),
        ("[a\\]]x", "]x"),
    ] {
        assert!(name_matches(pattern, name), "{pattern} {name}");
    }
    for (pattern, name) in [
        ("*doc*", "a.txt"),
        ("?.txt", "ab.txt"),
        ("[a-c]x", "dx"),
        ("[^a]x", "ax"),
        ("[!a]x", "bx"),
        ("a\\*b", "axb"),
        ("*.jpg", "a.jpg.bak"),
        // Broken patterns match nothing (restic refuses them).
        ("[", "["),
        ("[]a]", "a"),
        ("[a-]x", "ax"),
        ("x[a", "xa"),
        ("a\\", "a\\"),
    ] {
        assert!(!name_matches(pattern, name), "{pattern} {name}");
    }
    // What is typed becomes a pattern restic takes: what cannot be one is a part of the name.
    for (typed, pattern) in [
        ("doc", "*doc*"),
        (" *.pdf ", "*.pdf"),
        ("photos/2024", "*photos/2024*"),
        ("IMG_[0-9]?.jpg", "IMG_[0-9]?.jpg"),
        ("[^a\\]]x", "[^a\\]]x"),
        ("a\\[b", "*a\\[b*"),
        ("report [draft", "*report \\[draft*"),
        ("*.[jp", "*.\\[jp"),
        ("[]", "*\\[]*"),
        ("[a-]", "*\\[a-]*"),
        ("[a/b]*", "\\[a/b]*"),
        ("a\\b", "*a\\\\b*"),
        ("end\\", "*end\\\\*"),
    ] {
        assert_eq!(find_patterns(typed).unwrap()[0], pattern, "{typed}");
    }
    for (typed, name) in [
        ("report [draft", "My report [draft 2].txt"),
        ("*.[jp", "x.[jp"),
        ("[]", "a[].txt"),
        ("a\\b", "xa\\bx"),
        ("end\\", "the end\\"),
    ] {
        assert!(name_matches(&find_patterns(typed).unwrap()[0], name), "{typed} {name}");
    }
    // A set that may be a part of the name is looked for as it is written too; nothing else is twice.
    for (typed, plain) in [
        ("photo[1].jpg", "*photo\\[1].jpg*"),
        ("*[1].jpg", "*\\[1].jpg"),
        ("/srv/[a-c]/x", "*/srv/\\[a-c]/x*"),
    ] {
        assert_eq!(find_patterns(typed).unwrap()[1..], [plain], "{typed}");
    }
    assert!(name_matches(&find_patterns("photo[1].jpg").unwrap()[1], "Photo[1].jpg"));
    for typed in ["doc", "*.jpg", "a?c", "report [draft", "\\[1]"] {
        assert_eq!(find_patterns(typed).unwrap().len(), 1, "{typed}");
    }
    // One that starts with a dash is no option: it comes after "--".
    assert_eq!(find_patterns("-x").unwrap(), ["*-x*"]);
    for typed in ["", "  ", "a\nb"] {
        assert_eq!(find_patterns(typed), None, "{typed}");
    }
    // Many stars against a long name that never matches: at once.
    let started = Instant::now();
    assert!(!name_matches(&format!("{}b", "*a".repeat(90)), &"a".repeat(200)));
    assert!(name_matches(&"*a".repeat(90), &"a".repeat(200)));
    assert!(started.elapsed() < Duration::from_secs(1));
}

#[tokio::test]
async fn guards_the_socket() {
    let dir = tempfile::tempdir().unwrap();
    let core = start(dir.path(), Some(vec![u32::MAX - 1]), false).await;
    let (status, _, body) = call(&core.socket, "GET", "/api/v1/status", &[], "").await;
    assert_eq!((status, parsed(&body)["error"].clone()), (403, json!("forbidden")));
    core.stop.cancel();
    let dir = tempfile::tempdir().unwrap();
    let core = start(dir.path(), Some(vec![nix::unistd::getuid().as_raw()]), false).await;
    assert_eq!(call(&core.socket, "GET", "/healthz", &[], "").await.2, b"ok");
    let (status, _, body) = call(&core.socket, "POST", "/api/v1/key/reveal", &[], "{}").await;
    assert_eq!((status, parsed(&body)["error"].clone()), (403, json!("reauth_required")));
    let (status, _, body) = call(
        &core.socket,
        "POST",
        "/api/v1/state/copies/%73tate-20261211T001500Z/restore",
        &[],
        "{}",
    )
    .await;
    assert_eq!((status, parsed(&body)["error"].clone()), (400, json!("bad_request")));
    let (status, _, body) = call(
        &core.socket,
        "POST",
        "/api/v1/key/reveal",
        &[(HEADER_REAUTH, "1"), (HEADER_USER, "ann\"x")],
        "{}",
    )
    .await;
    assert_eq!((status, parsed(&body)["key"].clone()), (200, json!("global-key-123")));
    let (status, _, _) = call(&core.socket, "POST", "/api/v1/key/reveal", &[(HEADER_REAUTH, "1")], "{").await;
    assert_eq!(status, 400);
    let audit: Vec<String> = core
        .parts
        .logs
        .since(0)
        .into_iter()
        .filter(|l| l.source == SOURCE_AUDIT)
        .map(|l| l.text)
        .collect();
    assert!(audit.iter().any(|l| l.contains("by \"ann\\\"x\"")), "{audit:?}");
    assert!(audit.iter().any(|l| l == "Encryption key shown (global)"));
    assert_eq!(call(&core.socket, "GET", "/nothing", &[], "").await.0, 404);
    let big = "x".repeat(MAX_BODY + 1);
    assert_eq!(call(&core.socket, "PUT", "/api/v1/settings", &[], &big).await.0, 413);
    core.stop.cancel();
}

#[tokio::test]
async fn audit_counts_repeats() {
    let logs = LogBuffer::new(100, false);
    let audit = AuditLog::new(Arc::clone(&logs));
    audit.write("a");
    audit.write("a");
    audit.write("a");
    audit.write("b");
    audit.flush();
    let lines: Vec<String> = logs.since(0).into_iter().map(|l| l.text).collect();
    assert_eq!(lines, vec!["a", "a (and 2 more like it)", "b"]);
}

/// DELETE_DELAY_HOURS: the page cannot change the delay.
#[tokio::test]
async fn forced_delete_delay() {
    let dir = tempfile::tempdir().unwrap();
    let core = start(dir.path(), None, false).await;
    core.parts.engine.force_delete_delay(5);
    let (status, _, body) = call(&core.socket, "PUT", "/api/v1/settings", &[], "{\"delete_delay\": 1}").await;
    assert_eq!((status, parsed(&body)["error"].clone()), (409, json!("delete_delay_forced")));
    assert_eq!(
        call(&core.socket, "PUT", "/api/v1/settings", &[], "{\"delete_delay\": 0}")
            .await
            .0,
        200
    );
    let (_, _, body) = call(&core.socket, "GET", "/api/v1/deletions", &[], "").await;
    assert_eq!(
        (parsed(&body)["delay"].clone(), parsed(&body)["forced"].clone()),
        (json!(5), json!(true))
    );
}

#[tokio::test]
async fn approval_notice() {
    let dir = tempfile::tempdir().unwrap();
    let core = start(dir.path(), None, false).await;
    let notice = json!({"who": "anna", "what": "POST /api/v1/key", "reason": "rotation"}).to_string();
    assert_eq!(call(&core.socket, "POST", APPROVAL_NOTICE_PATH, &[], &notice).await.0, 200);
    assert_eq!(call(&core.socket, "POST", APPROVAL_NOTICE_PATH, &[], "{").await.0, 400);
    // Asked by the gateway alone, which audits the request itself.
    let notice_role = [(HEADER_ROLES, "operator")];
    assert_eq!(
        call(&core.socket, "POST", APPROVAL_NOTICE_PATH, &notice_role, &notice)
            .await
            .0,
        403
    );
    assert!(
        !core
            .parts
            .logs
            .since(0)
            .iter()
            .any(|l| l.source == SOURCE_AUDIT && l.text.contains("notice: 200"))
    );
}

#[tokio::test]
async fn repositories_plans_and_operations() {
    let dir = tempfile::tempdir().unwrap();
    let core = start(dir.path(), None, false).await;
    let socket = &core.socket;
    let location = dir.path().join("repos/disk").to_string_lossy().into_owned();
    // A storage whose folder is not there yet is ready, and says it: the first plan makes it.
    let document = json!({"name": "Disk", "kind": "local", "location": location}).to_string();
    let (status, _, body) = call(socket, "POST", "/api/v1/storages", &[], &document).await;
    assert_eq!(status, 201);
    let body = parsed(&body);
    assert_eq!(
        (&body["tested"]["state"], &body["tested"]["code"]),
        (&json!("ok"), &json!("storage_new"))
    );
    let storage = body["storage"]["id"].as_str().unwrap().to_string();
    std::fs::create_dir_all(&location).unwrap();
    let (status, _, body) = call(socket, "PUT", &format!("/api/v1/storages/{storage}"), &[], &document).await;
    assert_eq!((status, parsed(&body)["tested"]["state"].clone()), (200, json!("ok")));
    assert_eq!(
        parsed(
            &call(socket, "POST", &format!("/api/v1/storages/{storage}/test"), &[], "")
                .await
                .2
        )["state"],
        "ok"
    );
    assert_eq!(call(socket, "PUT", "/api/v1/storages/BAD", &[], "{}").await.0, 404);
    assert_eq!(call(socket, "POST", "/api/v1/storages", &[], "[1]").await.0, 400);
    assert_eq!(call(socket, "POST", "/api/v1/storages/zzzz9999/test", &[], "").await.0, 404);
    assert_eq!(call(socket, "POST", "/api/v1/repos/zzzz9999/test", &[], "").await.0, 404);
    // A plan: its repository is made when it is saved; then it runs now.
    std::fs::create_dir_all(dir.path().join("data")).unwrap();
    std::fs::write(dir.path().join("data/f.txt"), "content").unwrap();
    let data = dir.path().join("data").to_string_lossy().into_owned();
    let (status, _, body) = call(
        socket,
        "POST",
        "/api/v1/plans",
        &[],
        &json!({"name": "Data", "storage": storage, "path": "main", "paths": [data], "schedule": "0 3 * * *"}).to_string(),
    )
    .await;
    assert_eq!(status, 201, "{}", String::from_utf8_lossy(&body));
    let body = parsed(&body);
    let plan = body["plan"]["id"].as_str().unwrap().to_string();
    assert_eq!(body["tested"][&plan]["state"], "ok", "{body}");
    let id = plan.clone();
    assert_eq!(
        parsed(&call(socket, "POST", &format!("/api/v1/repos/{id}/test"), &[], "").await.2)["state"],
        "ok"
    );
    // Its folder in the storage, which now holds a repository.
    let folders = |path: &str| format!("/api/v1/storages/{storage}/folders?path={path}");
    let top = parsed(&call(socket, "GET", &folders(""), &[], "").await.2);
    assert_eq!((top["folders"].clone(), top["repo"].clone()), (json!(["main"]), json!(false)));
    assert_eq!(parsed(&call(socket, "GET", &folders("main"), &[], "").await.2)["repo"], true);
    assert_eq!(call(socket, "GET", &folders("..%2Fx"), &[], "").await.0, 400);
    assert_eq!(call(socket, "GET", &folders("missing"), &[], "").await.0, 400);
    assert_eq!(call(socket, "GET", "/api/v1/storages/zzzz9999/folders", &[], "").await.0, 404);
    assert_eq!(
        call(socket, "DELETE", &format!("/api/v1/storages/{storage}"), &[], "")
            .await
            .0,
        409
    );
    let (status, _, body) = call(socket, "POST", &format!("/api/v1/plans/{plan}/run"), &[], "").await;
    assert_eq!(status, 202);
    let op = parsed(&body)["id"].as_i64().unwrap();
    idle(&core).await;
    let (_, _, body) = call(socket, "GET", &format!("/api/v1/operations/{op}"), &[], "").await;
    assert_eq!(parsed(&body)["status"], SUCCESS);
    // The backup, and the recovery key added when the repository was created.
    let kinds: Vec<Value> = parsed(&call(socket, "GET", "/api/v1/operations?limit=5", &[], "").await.2)
        .as_array()
        .unwrap()
        .iter()
        .map(|o| o["kind"].clone())
        .collect();
    assert_eq!(kinds, [json!("backup"), json!("recovery")]);
    // The dashboard and the calendar.
    let board = parsed(&call(socket, "GET", "/api/v1/dashboard?days=7", &[], "").await.2);
    assert_eq!(
        (board["backups"].clone(), board["success_rate"].clone()),
        (json!(1), json!(1.0))
    );
    assert_eq!(board["days"].as_array().unwrap().len(), 7);
    assert_eq!(board["plans"][0]["state"], "ok");
    assert_eq!(
        (board["plans"][0]["size"].clone(), board["plans"][0]["uncompressed"].clone()),
        (json!(1234), json!(2000))
    );
    assert_eq!(board["sizes"][&storage].as_array().unwrap().last().unwrap(), 1234);
    assert_eq!(call(socket, "GET", "/api/v1/dashboard?days=0", &[], "").await.0, 400);
    // The room of a local storage is its filesystem's; an rclone one's, what it last told.
    assert!(board["space"][&storage]["total"].as_u64().unwrap() > 0);
    let mut cloud = core.parts.store.config().storage(&storage).unwrap().clone();
    cloud.kind = "rclone".into();
    let history = &core.parts.history;
    assert_eq!(
        storage_space(&cloud, history, &crate::disks::Watch::new(crate::disks::Paths::system())).unwrap(),
        Value::Null
    );
    history
        .set_meta(&format!("space:{storage}"), &json!({"used": 5, "at": 1.0}).to_string())
        .unwrap();
    assert_eq!(
        storage_space(&cloud, history, &crate::disks::Watch::new(crate::disks::Paths::system())).unwrap(),
        Value::Null
    );
    let told = json!({"total": 10, "free": 4, "used": 6, "at": 1.0});
    history.set_meta(&format!("space:{storage}"), &told.to_string()).unwrap();
    assert_eq!(
        storage_space(&cloud, history, &crate::disks::Watch::new(crate::disks::Paths::system())).unwrap(),
        told
    );
    #[allow(clippy::cast_possible_truncation)]
    let now = history::now() as i64;
    let (status, _, body) = call(
        socket,
        "GET",
        &format!("/api/v1/calendar?from={now}&to={}", now + 86400),
        &[],
        "",
    )
    .await;
    assert_eq!(status, 200);
    assert!(
        parsed(&body)["runs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["kind"] == "backup" && r["plan"] == json!(plan))
    );
    assert_eq!(call(socket, "GET", "/api/v1/calendar?from=5", &[], "").await.0, 400);
    assert_eq!(call(socket, "GET", "/api/v1/calendar?from=5&to=4", &[], "").await.0, 400);
    // A page of the history that says where it is, its filters, and the runs made by now.
    let page = parsed(&call(socket, "GET", "/api/v1/operations?meta=1&limit=1", &[], "").await.2);
    assert_eq!(
        (&page["total"], &page["newer"], &page["kinds"]),
        (&json!(2), &json!(0), &json!(["backup", "recovery"]))
    );
    assert_eq!(page["operations"][0]["id"], op);
    let next = format!("/api/v1/operations?meta=1&limit=1&before={op}");
    let page = parsed(&call(socket, "GET", &next, &[], "").await.2);
    assert_eq!((&page["total"], &page["newer"]), (&json!(2), &json!(1)));
    assert_eq!(page["operations"][0]["kind"], "recovery");
    for (filter, total) in [
        ("kind=backup", 1),
        ("kind=backup&status=failed", 0),
        ("kind=nothing", 0),
        ("status=success", 2),
    ] {
        let found = parsed(
            &call(socket, "GET", &format!("/api/v1/operations?meta=1&{filter}"), &[], "")
                .await
                .2,
        );
        assert_eq!(found["total"], total, "{filter}");
        let plain = parsed(&call(socket, "GET", &format!("/api/v1/operations?{filter}"), &[], "").await.2);
        assert_eq!(plain, found["operations"], "{filter}");
    }
    assert_eq!(call(socket, "GET", "/api/v1/operations?status=x", &[], "").await.0, 400);
    let (status, _, body) = call(
        socket,
        "GET",
        &format!("/api/v1/calendar/past?from={}&to={}", now - 3600, now + 60),
        &[],
        "",
    )
    .await;
    assert_eq!(status, 200);
    let past = parsed(&body);
    assert_eq!(
        (past["runs"].as_array().unwrap().len(), &past["truncated"]),
        (1, &json!(false))
    );
    assert_eq!(
        (&past["runs"][0]["id"], &past["runs"][0]["status"]),
        (&json!(op), &json!(SUCCESS))
    );
    assert_eq!(call(socket, "GET", "/api/v1/calendar/past?from=5&to=4", &[], "").await.0, 400);
    assert_eq!(call(socket, "GET", "/api/v1/operations?before=x", &[], "").await.0, 400);
    assert_eq!(call(socket, "GET", "/api/v1/operations/x", &[], "").await.0, 400);
    assert_eq!(call(socket, "GET", "/api/v1/operations/999", &[], "").await.0, 404);
    assert_eq!(call(socket, "POST", "/api/v1/operations/999/cancel", &[], "").await.0, 404);
    assert_eq!(
        call(socket, "POST", &format!("/api/v1/plans/{plan}/other"), &[], "").await.0,
        404
    );
    assert_eq!(
        call(
            socket,
            "PUT",
            &format!("/api/v1/plans/{plan}"),
            &[],
            &json!({"name": "Data", "storage": storage, "path": "main", "paths": [data]}).to_string()
        )
        .await
        .0,
        200
    );
    // A retention that removes more needs the password again; one that keeps more does not.
    let retention = |last: i64| {
        json!({"name": "Data", "storage": storage, "path": "main", "paths": [data],
               "retention": {"keep_last": last, "keep_daily": 0, "keep_weekly": 0, "keep_monthly": 0, "keep_yearly": 0}})
        .to_string()
    };
    let path = format!("/api/v1/plans/{plan}");
    // Only the last ones, where the default also kept days, weeks and months: removes more.
    assert_eq!(call(socket, "PUT", &path, &[], &retention(50)).await.0, 403);
    assert_eq!(
        call(socket, "PUT", &path, &[(HEADER_REAUTH, "1")], &retention(50)).await.0,
        200
    );
    let (status, _, body) = call(socket, "PUT", &path, &[], &retention(3)).await;
    assert_eq!((status, parsed(&body)["error"].clone()), (403, json!("reauth_required")));
    assert_eq!(core.parts.store.config().plan(&plan).unwrap().retention.keep_last, 50);
    assert_eq!(
        call(socket, "PUT", &path, &[(HEADER_REAUTH, "1")], &retention(3)).await.0,
        200
    );
    assert_eq!(call(socket, "PUT", &path, &[], &retention(4)).await.0, 200);
    // Status and metrics.
    let status = parsed(&call(socket, "GET", "/api/v1/status", &[], "").await.2);
    assert_eq!(status["plans"][0]["last"]["status"], SUCCESS);
    assert_eq!(status["checks"][0]["code"], "x");
    assert!(status["zone"]["offset"].is_string());
    assert_eq!(status["update"]["check"], true);
    assert_eq!(status["update"]["from_ui"], false);
    // The health of the install.
    let system = parsed(&call(socket, "GET", "/api/v1/system", &[], "").await.2);
    assert_eq!(system["version"], json!(*VERSION));
    assert_eq!(system["host"], "testhost");
    assert!(system["history_size"].as_u64().is_some_and(|n| n > 0), "{system}");
    let disk = &system["disks"][0];
    assert!(disk["total"].as_u64().unwrap() >= disk["free"].as_u64().unwrap(), "{system}");
    assert_eq!(
        disk["folders"][0],
        json!({"use": "config", "path": dir.path().to_string_lossy()})
    );
    assert!(disk_space(&[("config", "/nonexistent/x".to_string())]).is_empty());
    // Two folders of one filesystem are one disk; /proc is another.
    let here = dir.path().to_string_lossy().into_owned();
    let sub = dir.path().join("repos").to_string_lossy().into_owned();
    let disks = disk_space(&[("config", here.clone()), ("repo", sub.clone()), ("restore", "/proc".into())]);
    assert_eq!(
        disks[0]["folders"],
        json!([{"use": "config", "path": here}, {"use": "repo", "path": sub}])
    );
    assert_eq!(disks.len(), 2, "{disks:?}");
    // No release server here; installing needs the password again, then UPDATE_FROM_UI.
    assert_eq!(call(socket, "POST", "/api/v1/update/check", &[], "").await.0, 502);
    assert_eq!(call(socket, "POST", "/api/v1/update/install", &[], "").await.0, 403);
    let (code, _, body) = call(socket, "POST", "/api/v1/update/install", &[(HEADER_REAUTH, "1")], "").await;
    assert_eq!((code, parsed(&body)["error"].clone()), (409, json!("update_not_allowed")));
    let (_, _, metrics) = call(socket, "GET", "/metrics", &[], "").await;
    let metrics = String::from_utf8(metrics).unwrap();
    assert!(
        metrics.contains(&format!("quickrest_backup_last_status{{plan=\"Data\",id=\"{plan}\"}} 0")),
        "{metrics}"
    );
    assert!(metrics.contains("quickrest_repo_tested{repo=\"Data\""));
    // A backup that lacks something is the last one, with a warning, and not the last good one.
    let good = status["plans"][0]["last_good"].clone();
    let mut lacking = crate::history::OpRow {
        kind: BACKUP.into(),
        plan: Some(plan.clone()),
        repo: Some(id.clone()),
        trigger: "schedule".into(),
        status: "running".into(),
        queued: history::now(),
        ..Default::default()
    };
    let made = core.parts.history.add(&lacking).unwrap();
    (lacking.status, lacking.ended, lacking.summary) =
        (WARNING.into(), Some(history::now() + 5000.0), Some(json!({"lacks": true})));
    core.parts.history.update(made, &lacking, None).unwrap();
    let status = parsed(&call(socket, "GET", "/api/v1/status", &[], "").await.2);
    assert_eq!(
        (&status["plans"][0]["last"]["id"], &status["plans"][0]["last_good"]),
        (&json!(made), &good)
    );
    let metrics = String::from_utf8(call(socket, "GET", "/metrics", &[], "").await.2).unwrap();
    let ended = format!("quickrest_backup_last_success_timestamp_seconds{{plan=\"Data\",id=\"{plan}\"}} ");
    let said = metrics.lines().find_map(|line| line.strip_prefix(&ended)).unwrap();
    assert!(
        (said.parse::<f64>().unwrap() - good["ended"].as_f64().unwrap()).abs() < 1.0,
        "{metrics}"
    );
    assert!(metrics.contains(&format!("quickrest_backup_last_status{{plan=\"Data\",id=\"{plan}\"}} 1")));
    let board = parsed(&call(socket, "GET", "/api/v1/dashboard", &[], "").await.2);
    assert_eq!(board["plans"][0]["state"], "warned");
    core.parts.history.remove(&[made]).unwrap();
    // The clock set back while one ran: it took no time, not less than none.
    let whole = core.parts.history.last_good(BACKUP, &plan).unwrap().unwrap();
    let mut back = whole.row.clone();
    back.ended = back.started.map(|at| at - 3600.0);
    core.parts.history.update(whole.id, &back, None).unwrap();
    let metrics = String::from_utf8(call(socket, "GET", "/metrics", &[], "").await.2).unwrap();
    let took = format!("quickrest_backup_last_duration_seconds{{plan=\"Data\",id=\"{plan}\"}} 0");
    assert!(metrics.lines().any(|line| line == took), "{metrics}");
    core.parts.history.update(whole.id, &whole.row, None).unwrap();
    // A check that found errors: said in the status, on the dashboard and in the metrics.
    let mut look = crate::history::OpRow {
        kind: "check".into(),
        repo: Some(id.clone()),
        trigger: "schedule".into(),
        status: "failed".into(),
        queued: history::now(),
        error_code: Some("repo_damaged".into()),
        ..Default::default()
    };
    let metric = async || {
        let metrics = String::from_utf8(call(socket, "GET", "/metrics", &[], "").await.2).unwrap();
        let line = metrics.lines().find(|line| line.starts_with("quickrest_check_last_status{"));
        line.map(|line| line.rsplit(' ').next().unwrap().to_string())
    };
    let was = metric().await;
    let failed = core.parts.history.add(&look).unwrap();
    core.parts.history.update(failed, &look, None).unwrap();
    let status = parsed(&call(socket, "GET", "/api/v1/status", &[], "").await.2);
    let told = &status["plans"][0]["doubts"][0];
    assert_eq!((&told["id"], &told["damaged"]), (&json!(failed), &json!(true)), "{status}");
    let board = parsed(&call(socket, "GET", "/api/v1/dashboard", &[], "").await.2);
    assert_eq!(board["plans"][0]["state"], "damaged");
    assert_eq!(metric().await.as_deref(), Some("2"));
    look.status = SUCCESS.into();
    core.parts.history.update(failed, &look, None).unwrap();
    assert_eq!(metric().await.as_deref(), Some("0"));
    core.parts.history.remove(&[failed]).unwrap();
    assert_eq!(metric().await, was);
    // Snapshots, listing, download, restore.
    let (_, _, body) = call(socket, "GET", &format!("/api/v1/repos/{id}/snapshots?meta=1"), &[], "").await;
    let listed = parsed(&body);
    assert_eq!(listed["cached"], false, "read from the repository the first time");
    let snapshots = &listed["snapshots"];
    assert_eq!(snapshots[0]["plan"], plan);
    // Then kept, until an operation may change it, or asked again.
    let (_, _, body) = call(socket, "GET", &format!("/api/v1/repos/{id}/snapshots?meta=1"), &[], "").await;
    assert_eq!(
        (parsed(&body)["cached"].clone(), parsed(&body)["at"].clone()),
        (json!(true), listed["at"].clone())
    );
    let (_, _, body) = call(
        socket,
        "GET",
        &format!("/api/v1/repos/{id}/snapshots?meta=1&refresh=1"),
        &[],
        "",
    )
    .await;
    assert_eq!(parsed(&body)["cached"], false);
    // Without meta, the list as it always was: v1 stays as it is for other clients.
    let (_, _, body) = call(socket, "GET", &format!("/api/v1/repos/{id}/snapshots"), &[], "").await;
    assert_eq!(&parsed(&body), snapshots);
    let snapshot = snapshots[0]["id"].as_str().unwrap().to_string();
    let (status, _, body) = call(
        socket,
        "GET",
        &format!("/api/v1/repos/{id}/ls?snapshot={snapshot}&path={data}"),
        &[],
        "",
    )
    .await;
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&body));
    assert_eq!(parsed(&body)["entries"][0]["name"], "f.txt");
    // A path the snapshot does not hold, and a file, are not "a folder with nothing in it".
    for (path, status, code) in [
        (format!("{data}/nope"), 404, "path_missing"),
        (format!("{data}/f.txt"), 400, "path_not_folder"),
    ] {
        let (got, _, body) = call(
            socket,
            "GET",
            &format!("/api/v1/repos/{id}/ls?snapshot={snapshot}&path={path}"),
            &[],
            "",
        )
        .await;
        assert_eq!((got, parsed(&body)["error"].as_str()), (status, Some(code)), "{path}");
    }
    assert_eq!(
        call(socket, "GET", &format!("/api/v1/repos/{id}/ls?snapshot=-x"), &[], "")
            .await
            .0,
        400
    );
    assert_eq!(
        call(
            socket,
            "GET",
            &format!("/api/v1/repos/{id}/ls?snapshot=latest&path=a/../b"),
            &[],
            ""
        )
        .await
        .0,
        400
    );
    // What changed between two snapshots: a second backup with one more file.
    std::fs::write(format!("{data}/g.txt"), "more").unwrap();
    assert_eq!(
        call(socket, "POST", &format!("/api/v1/plans/{plan}/run"), &[], "").await.0,
        202
    );
    idle(&core).await;
    // The backup dropped the kept list: the new snapshot is in it.
    let listed = parsed(
        &call(socket, "GET", &format!("/api/v1/repos/{id}/snapshots?meta=1"), &[], "")
            .await
            .2,
    );
    assert_eq!(listed["cached"], false);
    let newest = listed["snapshots"][0]["id"].as_str().unwrap().to_string();
    assert_ne!(newest, snapshot);
    let (status, _, body) = call(
        socket,
        "GET",
        &format!("/api/v1/repos/{id}/diff?from={snapshot}&to={newest}"),
        &[],
        "",
    )
    .await;
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&body));
    let diff = parsed(&body);
    assert_eq!(diff["changes"], json!([{"path": format!("{data}/g.txt"), "modifier": "+"}]));
    assert_eq!(
        (diff["stats"]["added"]["files"].clone(), diff["truncated"].clone()),
        (json!(1), json!(false))
    );
    for query in [
        format!("from={snapshot}&to=latest"),
        format!("from=-x&to={newest}"),
        "from=&to=".into(),
    ] {
        assert_eq!(
            call(socket, "GET", &format!("/api/v1/repos/{id}/diff?{query}"), &[], "")
                .await
                .0,
            400
        );
    }
    // Finding a file by a part of its name, in any case, or by a glob.
    let found = parsed(
        &call(socket, "GET", &format!("/api/v1/repos/{id}/find?pattern=G.TX"), &[], "")
            .await
            .2,
    );
    assert_eq!(
        found["found"],
        json!([{"path": format!("{data}/g.txt"), "type": "file", "size": 4, "mtime": "2026-01-01T00:00:00Z", "snapshot": newest}])
    );
    // With the snapshots the matches are in, read with the search.
    assert_eq!(found["snapshots"].as_array().unwrap().len(), 1);
    assert_eq!(
        (found["snapshots"][0]["id"].as_str(), found["snapshots"][0]["plan"].as_str()),
        (Some(newest.as_str()), Some(plan.as_str()))
    );
    let found = parsed(
        &call(socket, "GET", &format!("/api/v1/repos/{id}/find?pattern=*.txt"), &[], "")
            .await
            .2,
    );
    assert_eq!(
        (found["found"].as_array().unwrap().len(), found["truncated"].clone()),
        (3, json!(false))
    );
    assert_eq!(found["snapshots"].as_array().unwrap().len(), 2);
    assert!(found["snapshots"][0]["time"].as_str() > found["snapshots"][1]["time"].as_str());
    // A folder whose name matches does not bring every file inside it along.
    let found = parsed(
        &call(socket, "GET", &format!("/api/v1/repos/{id}/find?pattern=dat"), &[], "")
            .await
            .2,
    );
    assert!(
        found["found"].as_array().unwrap().iter().all(|f| f["type"] == "dir"),
        "{found}"
    );
    for pattern in ["", "%0A", &"a".repeat(201)] {
        assert_eq!(
            call(socket, "GET", &format!("/api/v1/repos/{id}/find?pattern={pattern}"), &[], "")
                .await
                .0,
            400,
            "{pattern}"
        );
    }
    let file = format!("{data}/f.txt");
    let (status, headers, body) = call(
        socket,
        "GET",
        &format!("/api/v1/repos/{id}/download?snapshot={snapshot}&path={file}"),
        &[],
        "",
    )
    .await;
    assert_eq!((status, body.as_slice()), (200, b"content".as_slice()));
    assert!(
        headers[header::CONTENT_DISPOSITION]
            .to_str()
            .unwrap()
            .contains("filename=\"f.txt\"")
    );
    // One that breaks off before anything of it was given is an error like any other, and the log has it too.
    std::fs::write(dir.path().join("dump-breaks"), "").unwrap();
    let (status, _, body) = call(
        socket,
        "GET",
        &format!("/api/v1/repos/{id}/download?snapshot={snapshot}&path={file}"),
        &[],
        "",
    )
    .await;
    std::fs::remove_file(dir.path().join("dump-breaks")).unwrap();
    let why = parsed(&body)["problems"][0]["params"]["text"].clone();
    assert_eq!((status, why), (502, json!("Fatal: the storage went away")));
    let logged = |name: &str, how: &str| {
        let is_it = |line: &crate::procs::LogLine| {
            line.text.contains(&format!("/{name}\" from "))
                && line.text.contains(how)
                && line.text.ends_with("the storage went away")
        };
        core.parts.logs.since(0).iter().filter(|line| is_it(line)).count()
    };
    assert_eq!(logged("f.txt", " did not begin (exit 1): "), 1);
    // An empty file is a file: restic writes nothing and ends well.
    std::fs::write(format!("{data}/nothing"), "").unwrap();
    std::fs::write(format!("{data}/large"), "x".repeat(3 * DOWNLOAD_CHUNK)).unwrap();
    assert_eq!(
        call(socket, "POST", &format!("/api/v1/plans/{plan}/run"), &[], "").await.0,
        202
    );
    idle(&core).await;
    let (status, headers, body) = call(
        socket,
        "GET",
        &format!("/api/v1/repos/{id}/download?snapshot=latest&path={data}/nothing"),
        &[],
        "",
    )
    .await;
    assert_eq!((status, body.as_slice()), (200, b"".as_slice()));
    assert!(
        headers[header::CONTENT_DISPOSITION]
            .to_str()
            .unwrap()
            .contains("filename=\"nothing\"")
    );
    // Its size is told with it: the true one when it is small, that of the list of its folder when it is large. This
    // is believed as far as it is true: one that is shorter, or longer, is never taken for whole, not even where a
    // piece of it ends.
    let large = 3 * DOWNLOAD_CHUNK;
    for (name, size, whole) in [
        ("f.txt", 7, true),
        ("f.txt", 6, true),
        ("f.txt", 8, true),
        ("nothing", 3, true),
        ("large", large, true),
        ("large", large - 1, false),
        ("large", large + 1, false),
        ("large", DOWNLOAD_CHUNK, false),
        ("large", 2 * DOWNLOAD_CHUNK, false),
        ("large", 1, true),
    ] {
        let asked = format!("/api/v1/repos/{id}/download?snapshot=latest&path={data}/{name}&size={size}");
        let (status, headers, body) = call(socket, "GET", &asked, &[], "").await;
        let there = std::fs::read(format!("{data}/{name}")).unwrap();
        let told = headers
            .get(header::CONTENT_LENGTH)
            .map(|value| value.to_str().unwrap().to_string());
        if body == b"<broken>" {
            assert!(!whole, "{name} {size}");
            continue;
        }
        // As it is: never something else that looks whole. A size less than what came before the answer is not told.
        assert!(
            status == 200 && body == there,
            "{name} {size}: {status}, {} bytes",
            body.len()
        );
        let length = there.len();
        assert!(
            told.as_ref().is_none_or(|told| *told == length.to_string()),
            "{name} {size}: {told:?}"
        );
        assert!(told.is_some() || size != length, "{name} {size}");
    }
    let asked = format!("/api/v1/repos/{id}/download?snapshot=latest&path={data}&archive=zip&size=3");
    let (_, headers, body) = call(socket, "GET", &asked, &[], "").await;
    assert_eq!(
        (&headers[header::CONTENT_LENGTH], body.as_slice()),
        (&HeaderValue::from(11), b"ARCHIVE:zip".as_slice())
    );
    let lines: Vec<String> = core.parts.logs.since(0).into_iter().map(|line| line.text).collect();
    for why in [
        "it is larger than its size in the snapshot",
        "it has 1 bytes less than its size in the snapshot",
    ] {
        assert!(
            lines
                .iter()
                .any(|line| line.contains("/large\" from ") && line.ends_with(why)),
            "{lines:#?}"
        );
    }
    // One that breaks off halfway is never taken for whole, and only the log can say why.
    std::fs::write(dir.path().join("dump-breaks"), "").unwrap();
    for size in [String::new(), format!("&size={large}")] {
        let asked = format!("/api/v1/repos/{id}/download?snapshot=latest&path={data}/large{size}");
        let (status, _, body) = call(socket, "GET", &asked, &[], "").await;
        assert_eq!((status, body.as_slice()), (200, b"<broken>".as_slice()));
    }
    std::fs::remove_file(dir.path().join("dump-breaks")).unwrap();
    assert_eq!(logged("large", " broke off (exit 1): "), 2);
    for name in ["nothing", "large"] {
        std::fs::remove_file(format!("{data}/{name}")).unwrap();
    }
    assert_eq!(
        call(
            socket,
            "GET",
            &format!("/api/v1/repos/{id}/download?snapshot=latest&archive=rar"),
            &[],
            ""
        )
        .await
        .0,
        400
    );
    let (status, _, _) = call(
        socket,
        "GET",
        &format!("/api/v1/repos/{id}/download?snapshot=latest&path=/missing"),
        &[],
        "",
    )
    .await;
    assert_eq!(status, 502);
    let root = dir.path().join("restore").to_string_lossy().into_owned();
    let restore =
        |paths: Value, root: &str| json!({"snapshot": "latest", "paths": paths, "root": root, "name": "r1"}).to_string();
    assert_eq!(
        call(
            socket,
            "POST",
            &format!("/api/v1/repos/{id}/restore"),
            &[],
            &restore(json!([file]), &root)
        )
        .await
        .0,
        202
    );
    idle(&core).await;
    assert_eq!(
        call(
            socket,
            "POST",
            &format!("/api/v1/repos/{id}/restore"),
            &[],
            &restore(json!([]), &root)
        )
        .await
        .0,
        400
    );
    assert_eq!(
        call(
            socket,
            "POST",
            &format!("/api/v1/repos/{id}/restore"),
            &[],
            &restore(json!(["a/../b"]), &root)
        )
        .await
        .0,
        400
    );
    assert_eq!(
        call(
            socket,
            "POST",
            &format!("/api/v1/repos/{id}/restore"),
            &[],
            &restore(json!(["/"]), "/etc")
        )
        .await
        .0,
        400
    );
    assert_eq!(
        call(socket, "POST", &format!("/api/v1/repos/{id}/restore"), &[], "[]")
            .await
            .0,
        400
    );
    assert_eq!(
        call(
            socket,
            "POST",
            &format!("/api/v1/repos/{id}/restore"),
            &[],
            "{\"snapshot\": \"-\"}"
        )
        .await
        .0,
        400
    );
    assert_eq!(
        call(
            socket,
            "POST",
            &format!("/api/v1/repos/{id}/restore"),
            &[],
            &json!({"snapshot": "latest", "paths": ["/"]}).to_string()
        )
        .await
        .0,
        400
    );
    // A folder name that is a path, climbs or is empty: refused when asked, not when it runs.
    for name in ["../up", "a/b", "..", ".", "", "  ", "a\nb"] {
        let document = json!({"snapshot": "latest", "paths": ["/"], "root": root, "name": name}).to_string();
        let (status, _, body) = call(socket, "POST", &format!("/api/v1/repos/{id}/restore"), &[], &document).await;
        assert_eq!(
            (status, parsed(&body)["error"].clone()),
            (400, json!("restore_name_invalid")),
            "{name:?}"
        );
    }
    assert_eq!(call(socket, "POST", "/api/v1/repos/zzzz9999/restore", &[], "{}").await.0, 404);
    // Over the files in place: previewed with nothing written, then asked with the password again.
    let (restore_path, preview_path) = (
        format!("/api/v1/repos/{id}/restore"),
        format!("/api/v1/repos/{id}/restore/preview"),
    );
    let extra = format!("{data}/extra.txt");
    std::fs::write(&file, "changed").unwrap();
    std::fs::write(&extra, "new").unwrap();
    let back = json!({"snapshot": snapshot, "paths": [data], "into": "in_place", "existing": "rollback"}).to_string();
    let (status, _, body) = call(socket, "POST", &preview_path, &[], &back).await;
    let seen = parsed(&body);
    assert_eq!(status, 200, "{seen}");
    assert_eq!(
        (&seen["replace"], &seen["delete"], &seen["add"]),
        (&json!(1), &json!(2), &json!(0)),
        "the file rewritten, and the two the snapshot does not hold: {seen}"
    );
    assert_eq!(
        (&seen["bytes"], &seen["partial"], &seen["truncated"]),
        (&json!(7), &json!(false), &json!(false))
    );
    assert!(seen["free"].as_u64().is_some_and(|free| free > 0));
    let changes = seen["changes"].as_array().unwrap();
    assert!(changes.contains(&json!({"action": "replace", "path": file})), "{seen}");
    assert!(changes.contains(&json!({"action": "delete", "path": extra})), "{seen}");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "changed", "a preview writes nothing");
    assert!(std::path::Path::new(&extra).exists());
    assert_eq!(seen["spared"], json!([]));
    // A folder made since, holding a file the plan's backups leave out: restic would delete
    // the folder whole, so it is kept as it is, and the preview says so.
    let mut document = serde_json::to_value(core.parts.store.config().plan(&plan).unwrap()).unwrap();
    document["excludes"] = json!(["*.tmp"]);
    core.parts.store.save_plan(Some(&plan), &document).await.unwrap();
    let made = format!("{data}/made-since");
    std::fs::create_dir_all(format!("{made}/deep")).unwrap();
    std::fs::write(format!("{made}/deep/scratch.tmp"), "never in a backup").unwrap();
    std::fs::write(format!("{made}/notes.txt"), "new").unwrap();
    let (status, _, body) = call(socket, "POST", &preview_path, &[], &back).await;
    let seen = parsed(&body);
    assert_eq!(
        (status, &seen["spared"], &seen["delete"]),
        (200, &json!([made]), &json!(2)),
        "{seen}"
    );
    assert!(std::path::Path::new(&format!("{made}/deep/scratch.tmp")).exists());
    std::fs::remove_dir_all(&made).unwrap();
    document["excludes"] = json!([]);
    core.parts.store.save_plan(Some(&plan), &document).await.unwrap();
    // A preview of a new folder makes no folder, and no operation.
    let fresh =
        json!({"snapshot": snapshot, "paths": [file], "root": root, "name": "seen-only", "full_paths": false}).to_string();
    let (status, _, body) = call(socket, "POST", &preview_path, &[], &fresh).await;
    assert_eq!(
        (status, parsed(&body)["add"].clone()),
        (200, json!(1)),
        "{}",
        String::from_utf8_lossy(&body)
    );
    assert!(!dir.path().join("restore/seen-only").exists());
    assert_eq!(core.parts.engine.active_count(), 0);
    let (status, _, body) = call(socket, "POST", &restore_path, &[], &back).await;
    assert_eq!((status, parsed(&body)["error"].clone()), (403, json!("reauth_required")));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "changed");
    // Where a disk is not mounted, neither a preview nor a restore, unless asked so; but with a command of
    // the plan before a restore, which may mount it: then the restore looks when it runs.
    let crate::disks::Paths { fstab, mountinfo, .. } = crate::disks::tests::paths_in(dir.path());
    std::fs::write(&mountinfo, "36 1 8:1 / / rw - ext4 /dev/sda1 rw\n").unwrap();
    let real = std::fs::canonicalize(&data).unwrap();
    std::fs::write(&fstab, format!("nas:/share {} nfs4 nofail 0 0\n", real.display())).unwrap();
    let words = format!("nas:/share is not mounted at {}", real.display());
    let problem = json!([{"field": "", "code": "restore_unmounted", "params": {"text": words}}]);
    for (path, headers) in [(&preview_path, &[][..]), (&restore_path, &[(HEADER_REAUTH, "1")][..])] {
        let (status, _, body) = call(socket, "POST", path, headers, &back).await;
        let said = parsed(&body);
        assert_eq!(
            (status, &said["error"], &said["problems"]),
            (409, &json!("restore_unmounted"), &problem),
            "{path}"
        );
    }
    let mut asked = parsed(back.as_bytes());
    asked["without_disk"] = json!(true);
    assert_eq!(call(socket, "POST", &preview_path, &[], &asked.to_string()).await.0, 200);
    document["hooks"] = json!({"restore_before": "mount.sh"});
    let open = std::os::unix::fs::PermissionsExt::from_mode(0o755);
    std::fs::set_permissions(dir.path().join("hooks"), open).unwrap();
    crate::procs::tests::program(&dir.path().join("hooks/mount.sh"), "#!/bin/sh\n");
    core.parts.store.save_plan(Some(&plan), &document).await.unwrap();
    assert_eq!(call(socket, "POST", &preview_path, &[], &back).await.0, 200);
    // While one is under way QuickRest does not update itself: that would stop it halfway.
    let go = dir.path().join("go");
    let waits = format!("#!/bin/sh\nwhile [ ! -e {} ]; do sleep 0.05; done\nexit 1\n", go.display());
    crate::procs::tests::program(&dir.path().join("hooks/mount.sh"), &waits);
    assert_eq!(
        call(socket, "POST", &restore_path, &[(HEADER_REAUTH, "1")], &back).await.0,
        202
    );
    let update = async || {
        let answer = call(socket, "POST", "/api/v1/update/install", &[(HEADER_REAUTH, "1")], "").await;
        parsed(&answer.2)["error"].clone()
    };
    assert_eq!(update().await, "update_restore");
    std::fs::write(&go, "").unwrap();
    idle(&core).await;
    // Anything else goes on after it, or is asked again.
    let engine = &core.parts.engine;
    let other = engine
        .submit(crate::engine::UNLOCK, &plan, None, "schedule", json!({"delay": 600}))
        .await;
    assert_eq!(update().await, "update_not_allowed");
    assert!(engine.cancel(other.ok().unwrap().id).await);
    document["hooks"] = json!({});
    core.parts.store.save_plan(Some(&plan), &document).await.unwrap();
    std::fs::remove_file(&fstab).unwrap();
    // What is refused is refused before the password is asked for, and in a preview too.
    for (document, code) in [
        (
            json!({"snapshot": snapshot, "paths": ["/etc/passwd"], "into": "in_place"}),
            "restore_outside_plan",
        ),
        (
            json!({"snapshot": snapshot, "paths": [data], "into": "folder", "folder": "/etc"}),
            "restore_outside_inplace",
        ),
        (
            json!({"snapshot": snapshot, "paths": [data], "into": "folder", "folder": "x"}),
            "restore_folder_invalid",
        ),
        (
            json!({"snapshot": snapshot, "paths": [data], "into": "nowhere"}),
            "restore_into_invalid",
        ),
        (
            json!({"snapshot": snapshot, "paths": [data], "into": "in_place", "existing": "all"}),
            "restore_existing_invalid",
        ),
        (
            json!({"snapshot": snapshot, "paths": [data], "root": root, "name": "n", "existing": "rollback"}),
            "restore_option_invalid",
        ),
        (
            json!({"snapshot": "latest", "paths": [data], "into": "in_place", "backup_first": true}),
            "restore_option_invalid",
        ),
        (
            json!({"snapshot": snapshot, "paths": [data], "root": root, "name": "r1"}),
            "restore_exists",
        ),
    ] {
        for path in [&restore_path, &preview_path] {
            let (status, _, body) = call(socket, "POST", path, &[(HEADER_REAUTH, "1")], &document.to_string()).await;
            assert_eq!(
                (status, parsed(&body)["error"].clone()),
                (400, json!(code)),
                "{path} {document}"
            );
        }
    }
    // A restorer may, with the password again; an operator may not even look.
    let restorer = [(HEADER_ROLES, "restorer"), (HEADER_REAUTH, "1")];
    for roles in ["viewer", "operator"] {
        for path in [&restore_path, &preview_path] {
            assert_eq!(
                call(socket, "POST", path, &[(HEADER_ROLES, roles), (HEADER_REAUTH, "1")], &back)
                    .await
                    .0,
                403
            );
        }
        assert_eq!(
            call(socket, "GET", "/api/v1/restore/folders", &[(HEADER_ROLES, roles)], "")
                .await
                .0,
            403
        );
    }
    // Replacing what differs deletes nothing: the files made since stay.
    let replace = back.replace("rollback", "replace");
    assert_eq!(call(socket, "POST", &restore_path, &restorer, &replace).await.0, 202);
    idle(&core).await;
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "content");
    std::fs::remove_file(&extra).unwrap();
    let said = core.parts.logs.since(0).iter().any(|l| {
        l.source == SOURCE_AUDIT
            && l.text
                .contains("over existing files (where they were, existing files: replace)")
    });
    assert!(said, "a restore over files is in the audit");
    // The folders a restore may be sent to: names only, inside RESTORE_INPLACE_ROOTS.
    let inplace = dir.path().join("inplace");
    std::fs::create_dir_all(inplace.join("team")).unwrap();
    std::fs::write(inplace.join("a-file"), "x").unwrap();
    let (_, _, body) = call(socket, "GET", "/api/v1/restore/folders", &[(HEADER_ROLES, "restorer")], "").await;
    assert_eq!(parsed(&body)["folders"], json!([data, inplace]));
    let listed = format!("/api/v1/restore/folders?path={}", inplace.display());
    let (_, _, body) = call(socket, "GET", &listed, &[], "").await;
    assert_eq!(
        (parsed(&body)["folders"].clone(), parsed(&body).get("files").cloned()),
        (json!(["team"]), None)
    );
    assert_eq!(call(socket, "GET", "/api/v1/restore/folders?path=/etc", &[], "").await.0, 400);
    let (_, _, body) = call(socket, "GET", "/api/v1/config", &[], "").await;
    assert_eq!(parsed(&body)["roots"]["inplace"], json!([data, inplace]));
    // Repository operations and a duplicate.
    assert_eq!(
        call(socket, "POST", &format!("/api/v1/repos/{id}/stats"), &[], "").await.0,
        202
    );
    idle(&core).await;
    let lock = core.parts.engine.repo_lock(&id);
    let held = lock.write_owned().await;
    // Held alone: a read of the page says so, rather than waiting past the gateway.
    for path in [
        format!("/api/v1/repos/{id}/snapshots?refresh=1"),
        format!("/api/v1/repos/{id}/find?pattern=x"),
        format!("/api/v1/repos/{id}/ls?snapshot=latest&path=/"),
    ] {
        let (status, _, body) = call(socket, "GET", &path, &[], "").await;
        assert_eq!((status, parsed(&body)["error"].clone()), (409, json!("repo_busy")), "{path}");
    }
    drop(held);
    // One that waits to have it alone, behind a long operation, does not keep the page from reading.
    let long = core.parts.engine.turns(&id).share().await;
    assert_eq!(
        call(socket, "POST", &format!("/api/v1/repos/{id}/check"), &[], "").await.0,
        202
    );
    tokio::time::sleep(Duration::from_millis(100)).await;
    let (status, _, body) = call(socket, "GET", &format!("/api/v1/repos/{id}/snapshots?refresh=1"), &[], "").await;
    assert_eq!((status, core.parts.engine.active_count()), (200, 1), "{}", parsed(&body));
    drop(long);
    idle(&core).await;
    let held = core.parts.engine.repo_lock(&id).write_owned().await;
    assert_eq!(
        call(socket, "POST", &format!("/api/v1/repos/{id}/prune"), &[], "").await.0,
        202
    );
    let (status, _, body) = call(socket, "POST", &format!("/api/v1/repos/{id}/prune"), &[], "").await;
    assert_eq!((status, parsed(&body)["error"].clone()), (409, json!("already_queued")));
    let running = parsed(&body)["operation"]["id"].as_i64().unwrap();
    // The history cannot be written, as on a full disk: nothing starts, and the page says why.
    let db = rusqlite::Connection::open(dir.path().join("history.db")).unwrap();
    db.execute_batch(
        "CREATE TRIGGER full BEFORE INSERT ON operations BEGIN SELECT RAISE(FAIL, 'database or disk is full'); END",
    )
    .unwrap();
    let (status, _, body) = call(socket, "POST", &format!("/api/v1/repos/{id}/stats"), &[], "").await;
    assert_eq!((status, parsed(&body)["error"].clone()), (500, json!("history_unwritable")));
    let told = |line: &crate::procs::LogLine| line.text.contains("stats not started, the history cannot be written");
    assert!(core.parts.logs.since(0).iter().any(told));
    db.execute_batch("DROP TRIGGER full").unwrap();
    assert_eq!(
        call(socket, "POST", &format!("/api/v1/operations/{running}/cancel"), &[], "")
            .await
            .0,
        200
    );
    drop(held);
    assert_eq!(
        call(socket, "POST", &format!("/api/v1/repos/{id}/nothing"), &[], "").await.0,
        404
    );
    assert_eq!(call(socket, "POST", "/api/v1/repos/zzzz9999/check", &[], "").await.0, 404);
    // Forget chosen snapshots.
    let forget = |ids: Value| json!({"snapshots": ids}).to_string();
    assert_eq!(
        call(
            socket,
            "POST",
            &format!("/api/v1/repos/{id}/snapshots/forget"),
            &[(HEADER_REAUTH, "1")],
            &forget(json!(["latest"]))
        )
        .await
        .0,
        400
    );
    assert_eq!(
        call(
            socket,
            "POST",
            &format!("/api/v1/repos/{id}/snapshots/forget"),
            &[(HEADER_REAUTH, "1")],
            &forget(json!([]))
        )
        .await
        .0,
        400
    );
    assert_eq!(
        call(
            socket,
            "POST",
            &format!("/api/v1/repos/{id}/snapshots/forget"),
            &[(HEADER_REAUTH, "1")],
            &forget(json!([snapshot]))
        )
        .await
        .0,
        202
    );
    idle(&core).await;
    assert_eq!(
        call(
            socket,
            "POST",
            "/api/v1/repos/zzzz9999/snapshots/forget",
            &[(HEADER_REAUTH, "1")],
            "{}"
        )
        .await
        .0,
        404
    );
    // Deleting snapshots needs the password again.
    let (status, _, body) = call(
        socket,
        "POST",
        &format!("/api/v1/repos/{id}/snapshots/forget"),
        &[],
        &forget(json!([snapshot])),
    )
    .await;
    assert_eq!((status, parsed(&body)["error"].clone()), (403, json!("reauth_required")));
    // With a delay, a deletion waits: written down, listed, told as one that a person asked for, kept by an operator.
    let delay = |hours: i64| json!({"delete_delay": hours}).to_string();
    assert_eq!(call(socket, "PUT", "/api/v1/settings", &[], &delay(2)).await.0, 200);
    let told = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&told);
    core.parts
        .engine
        .set_on_delayed(Box::new(move |_, many, _, usual| seen.lock().unwrap().push((many, usual))));
    let (status, _, body) = call(
        socket,
        "POST",
        &format!("/api/v1/repos/{id}/snapshots/forget"),
        &[(HEADER_REAUTH, "1"), (HEADER_USER, "sso:j%C3%BCrgen")],
        &forget(json!([snapshot])),
    )
    .await;
    assert_eq!((status, parsed(&body)["delayed"].clone()), (200, json!(1)));
    assert_eq!(*told.lock().unwrap(), [(1, false)]);
    let viewer = [(HEADER_ROLES, "viewer")];
    let (status, _, body) = call(socket, "GET", "/api/v1/deletions", &viewer, "").await;
    let list = parsed(&body);
    assert_eq!(
        (status, list["delay"].clone(), list["forced"].clone()),
        (200, json!(2), json!(false))
    );
    assert_eq!(list["deletions"][0]["by"], "sso:jürgen", "a name the gateway encoded");
    let deletion = list["deletions"][0]["id"].as_str().unwrap().to_string();
    let (_, _, body) = call(socket, "GET", "/api/v1/status", &[], "").await;
    assert_eq!(parsed(&body)["delete_delay"], 2);
    assert_eq!(parsed(&body)["deletions"]["waiting"], 1);
    // A body without the delay keeps it: leaving it out is no way to end it.
    assert_eq!(call(socket, "PUT", "/api/v1/settings", &[], "{}").await.0, 200);
    let (_, _, body) = call(socket, "GET", "/api/v1/status", &[], "").await;
    assert_eq!(parsed(&body)["delete_delay"], 2);
    // A shorter delay needs the password again; a longer one does not.
    let (status, _, body) = call(socket, "PUT", "/api/v1/settings", &[], &delay(1)).await;
    assert_eq!((status, parsed(&body)["error"].clone()), (403, json!("reauth_required")));
    assert_eq!(call(socket, "PUT", "/api/v1/settings", &[], &delay(3)).await.0, 200);
    let keep = json!({"ids": [deletion]}).to_string();
    assert_eq!(call(socket, "POST", "/api/v1/deletions/keep", &viewer, &keep).await.0, 403);
    let operator = [(HEADER_ROLES, "operator"), (HEADER_USER, "olga")];
    let (status, _, body) = call(socket, "POST", "/api/v1/deletions/keep", &operator, &keep).await;
    assert_eq!((status, parsed(&body)["kept"].clone()), (200, json!(1)));
    assert_eq!(call(socket, "POST", "/api/v1/deletions/keep", &operator, &keep).await.0, 404);
    assert_eq!(call(socket, "POST", "/api/v1/deletions/keep", &operator, "{}").await.0, 400);
    assert_eq!(call(socket, "POST", "/api/v1/deletions/keep", &operator, "[").await.0, 400);
    assert!(core.parts.logs.since(0).iter().any(|l| l.source == SOURCE_AUDIT
        && l.text.contains(&format!("Snapshot {snapshot}"))
        && l.text.contains("kept by \"olga\"")));
    assert!(core.parts.engine.deletions.list().is_empty());
    let reauth = [(HEADER_REAUTH, "1")];
    // Nor from the console: it would not wait.
    let typed = json!({"args": ["forget", snapshot]}).to_string();
    let write = format!("/api/v1/plans/{plan}/command/write");
    let (status, _, body) = call(socket, "POST", &write, &reauth, &typed).await;
    assert_eq!((status, parsed(&body)["error"].clone()), (409, json!("deletions_delayed")));
    assert_eq!(call(socket, "PUT", "/api/v1/settings", &reauth, &delay(0)).await.0, 200);
    // Pinning a snapshot: an operator may, a viewer may not; the list says it is pinned,
    // under its new ID, and leaves QuickRest's tag out of its tags.
    let pin = format!("/api/v1/repos/{id}/snapshots/pin");
    let unpin = format!("/api/v1/repos/{id}/snapshots/unpin");
    let (_, _, body) = call(socket, "GET", &format!("/api/v1/repos/{id}/snapshots"), &[], "").await;
    let snapshot = parsed(&body)[0]["id"].as_str().unwrap().to_string();
    let one = json!({"snapshot": snapshot}).to_string();
    assert_eq!(call(socket, "POST", &pin, &viewer, &one).await.0, 403);
    assert_eq!(call(socket, "POST", &pin, &operator, "{}").await.0, 400);
    assert_eq!(
        call(socket, "POST", &pin, &operator, r#"{"snapshot": "latest"}"#).await.0,
        400
    );
    assert_eq!(
        call(socket, "POST", "/api/v1/repos/zzzz9999/snapshots/pin", &operator, &one)
            .await
            .0,
        404
    );
    assert_eq!(call(socket, "POST", &pin, &operator, &one).await.0, 202);
    idle(&core).await;
    assert!(core.parts.logs.since(0).iter().any(|l| l.source == SOURCE_AUDIT
        && l.text.contains(&format!("Snapshot {snapshot}"))
        && l.text.contains("pinned by \"olga\"")));
    let (_, _, body) = call(socket, "GET", &format!("/api/v1/repos/{id}/snapshots"), &[], "").await;
    let listed = parsed(&body);
    let pinned: Vec<&Value> = listed.as_array().unwrap().iter().filter(|s| s["pinned"] == true).collect();
    assert_eq!(pinned.len(), 1, "{listed}");
    assert_ne!(pinned[0]["id"], snapshot);
    assert!(
        listed
            .as_array()
            .unwrap()
            .iter()
            .all(|s| s["tags"].as_array().unwrap().iter().all(|t| t != "qr-pin")),
        "{listed}"
    );
    let snapshot = pinned[0]["id"].as_str().unwrap().to_string();
    let one = json!({"snapshot": snapshot}).to_string();
    // Unpinning lets the retention remove it: the password again, and an admin.
    let (status, _, body) = call(socket, "POST", &unpin, &[], &one).await;
    assert_eq!((status, parsed(&body)["error"].clone()), (403, json!("reauth_required")));
    let operator_again = [(HEADER_ROLES, "operator"), (HEADER_REAUTH, "1")];
    assert_eq!(call(socket, "POST", &unpin, &operator_again, &one).await.0, 403);
    assert_eq!(call(socket, "POST", &unpin, &reauth, &one).await.0, 202);
    idle(&core).await;
    let (_, _, body) = call(socket, "GET", &format!("/api/v1/repos/{id}/snapshots"), &[], "").await;
    let listed = parsed(&body);
    assert!(listed.as_array().unwrap().iter().all(|s| s["pinned"] == false), "{listed}");
    let snapshot = listed[0]["id"].as_str().unwrap().to_string();
    // Nor by the retention, asked for while the last backup lacks something that the older ones have.
    let retention = format!("/api/v1/plans/{plan}/forget");
    let kept = format!("stood:{plan}");
    let waits = json!({"files": 9, "on": {}, "waits": true}).to_string();
    core.parts.history.set_meta(&kept, &waits).unwrap();
    let (status, _, body) = call(socket, "POST", &retention, &[], "").await;
    assert_eq!((status, parsed(&body)["error"].clone()), (409, json!("retention_waits")));
    core.parts.history.delete_meta(&kept).unwrap();
    // On a storage that refuses deletions, nothing is forgotten nor pruned from here.
    core.parts.store.edit_config(|config| {
        for s in &mut config.storages {
            s.append_only = true;
        }
    });
    for path in [format!("/api/v1/plans/{plan}/forget"), format!("/api/v1/repos/{id}/prune")] {
        let (status, _, body) = call(socket, "POST", &path, &[], "").await;
        assert_eq!(
            (status, parsed(&body)["error"].clone()),
            (409, json!("storage_append_only")),
            "{path}"
        );
    }
    let (status, _, body) = call(
        socket,
        "POST",
        &format!("/api/v1/repos/{id}/snapshots/forget"),
        &[(HEADER_REAUTH, "1")],
        &forget(json!([snapshot])),
    )
    .await;
    assert_eq!((status, parsed(&body)["error"].clone()), (409, json!("storage_append_only")));
    // Nor pinned: restic removes the snapshot it writes again.
    let (status, _, body) = call(socket, "POST", &pin, &operator, &json!({"snapshot": snapshot}).to_string()).await;
    assert_eq!((status, parsed(&body)["error"].clone()), (409, json!("storage_append_only")));
    let (status, _, body) = call(
        socket,
        "POST",
        &format!("/api/v1/plans/{plan}/command/write"),
        &[(HEADER_REAUTH, "1")],
        &json!({"args": ["tag", "--add", "x", "latest"]}).to_string(),
    )
    .await;
    assert_eq!((status, parsed(&body)["error"].clone()), (409, json!("storage_append_only")));
    assert_eq!(
        call(socket, "POST", &format!("/api/v1/repos/{id}/check"), &[], "").await.0,
        202
    );
    // Its maintenance takes a login typed now, behind the password.
    let maintain = format!("/api/v1/repos/{id}/maintain");
    let reauth = [(HEADER_REAUTH, "1")];
    assert_eq!(call(socket, "POST", &maintain, &[], "{}").await.0, 403);
    for (document, code) in [
        (json!({"login": {"user": 3}, "prune": true}), "login_invalid"),
        (json!({"login": {"User": "x"}, "prune": true}), "login_invalid"),
        (json!({"login": {"user": "a\nb"}, "prune": true}), "login_invalid"),
        (json!({"address": "ftp://x/", "prune": true}), "location_invalid"),
        (json!({"address": "http://u:p@nas/", "prune": true}), "location_invalid"),
        (json!({"login": {}}), "maintenance_empty"),
    ] {
        let (status, _, body) = call(socket, "POST", &maintain, &reauth, &document.to_string()).await;
        assert_eq!((status, parsed(&body)["error"].clone()), (400, json!(code)), "{document}");
    }
    let document = json!({"login": {"user": "admin", "password": "pw"}, "address": "http://nas.lan:8001/", "retention": true});
    assert_eq!(call(socket, "POST", &maintain, &reauth, &document.to_string()).await.0, 202);
    idle(&core).await;
    assert_eq!(
        call(socket, "POST", "/api/v1/repos/zzzz9999/maintain", &reauth, "{}").await.0,
        404
    );
    // Through rclone the login may be a private key, longer than a password and on more than
    // one line: it is taken as a storage's own is.
    core.parts.store.edit_config(|config| {
        for s in &mut config.storages {
            s.kind = "rclone".into();
            s.rclone_type = "sftp".into();
        }
    });
    let key = format!(
        "-----BEGIN KEY-----\n{}-----END KEY-----\n",
        format!("{}\n", "a".repeat(70)).repeat(50)
    );
    for (login, answer) in [
        (json!({"user": "admin", "key_pem": key}), 202),
        (json!({"user": "a\nb"}), 400),
        (json!({"key_pem": "a".repeat(20_000)}), 400),
    ] {
        let document = json!({"login": login, "prune": true});
        let (status, _, body) = call(socket, "POST", &maintain, &reauth, &document.to_string()).await;
        assert_eq!(status, answer, "{body:?}");
        if answer == 400 {
            assert_eq!(parsed(&body)["error"], "login_invalid");
        } else {
            let op = parsed(&body)["id"].as_i64().unwrap();
            if let Some(op) = core.parts.engine.active(op) {
                op.finished().await;
            }
        }
    }
    core.parts.store.edit_config(|config| {
        for s in &mut config.storages {
            s.kind = "rest".into();
            s.rclone_type = String::new();
            s.append_only = false;
        }
    });
    let (status, _, body) = call(socket, "POST", &maintain, &reauth, &document.to_string()).await;
    assert_eq!((status, parsed(&body)["error"].clone()), (409, json!("not_append_only")));
    // Delete: plan first (a storage in use cannot go).
    assert_eq!(call(socket, "DELETE", &format!("/api/v1/plans/{plan}"), &[], "").await.0, 200);
    assert_eq!(call(socket, "DELETE", &format!("/api/v1/plans/{plan}"), &[], "").await.0, 404);
    assert_eq!(
        call(socket, "DELETE", &format!("/api/v1/storages/{storage}"), &[], "")
            .await
            .0,
        200
    );
    assert_eq!(
        call(socket, "DELETE", &format!("/api/v1/storages/{storage}"), &[], "")
            .await
            .0,
        404
    );
    core.stop.cancel();
}

/// What a plan that stays on the disk of its folders leaves out is told in the count of a draft, less what it leaves out
/// anyway; one that does not backs it up.
#[tokio::test]
async fn what_is_on_another_disk_is_told() {
    let dir = tempfile::tempdir().unwrap();
    let top = std::fs::canonicalize(dir.path()).unwrap();
    // Every machine has other filesystems in it.
    let dev = vec!["/dev".to_string()];
    let roots = crate::config::Roots {
        backup: dev.clone(),
        ..crate::config::Roots::default()
    };
    let core = start_on(crate::store::tests::store_with(&top, roots), &top, None, false, None).await;
    let count = async |more: Value| {
        let mut document = json!({"paths": dev});
        document.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        let (status, _, body) = call(&core.socket, "POST", "/api/v1/plans/dry-run", &[], &document.to_string()).await;
        assert_eq!(status, 200, "{}", parsed(&body));
        parsed(&body)["other_disks"].as_array().unwrap().clone()
    };
    let shm = json!("/dev/shm");
    assert!(count(json!({"one_file_system": true})).await.contains(&shm));
    assert_eq!(count(json!({"one_file_system": false})).await, [] as [Value; 0]);
    let without = json!({"one_file_system": true, "excludes": ["/dev/shm"]});
    assert!(!count(without).await.contains(&shm));
}

/// The repositories of this machine among the folders of a plan are told where they matter: with the plan,
/// in the count of a draft, and before a restore, which does not go over them.
#[tokio::test]
async fn the_repositories_among_the_files_are_told() {
    let dir = tempfile::tempdir().unwrap();
    let top = std::fs::canonicalize(dir.path()).unwrap();
    let at = |name: &str| top.join(name).to_string_lossy().into_owned();
    let srv = vec![at("srv")];
    let roots = crate::config::Roots {
        backup: srv.clone(),
        restore: vec![at("restore")],
        inplace: srv.clone(),
        repo: srv.clone(),
    };
    for name in ["srv/docs", "srv/backups"] {
        std::fs::create_dir_all(top.join(name)).unwrap();
    }
    std::fs::write(top.join("srv/docs/a.txt"), "hello").unwrap();
    let core = start_on(crate::store::tests::store_with(&top, roots), &top, None, false, None).await;
    let socket = &core.socket;
    let document = json!({"name": "Disk", "kind": "local", "location": at("srv/backups")}).to_string();
    let (_, _, body) = call(socket, "POST", "/api/v1/storages", &[], &document).await;
    let storage = parsed(&body)["storage"]["id"].as_str().unwrap().to_string();
    let mut document = json!({"name": "All", "storage": storage, "path": "own", "paths": srv, "forget": false});
    let (status, _, body) = call(socket, "POST", "/api/v1/plans", &[], &document.to_string()).await;
    assert_eq!(status, 201, "{}", parsed(&body));
    let id = parsed(&body)["plan"]["id"].as_str().unwrap().to_string();
    let own = at("srv/backups/own");
    let held = json!([{"path": own, "plan": id, "left_out": true}]);
    let config = parsed(&call(socket, "GET", "/api/v1/config", &[], "").await.2);
    assert_eq!(config["plans"][0]["repositories"], held);
    document["id"] = json!(id);
    let (_, _, body) = call(socket, "POST", "/api/v1/plans/dry-run", &[], &document.to_string()).await;
    assert_eq!(parsed(&body)["repositories"], held, "{}", parsed(&body));
    // What the system makes up there is not counted, and told.
    let files = parsed(&body)["files"].clone();
    assert_eq!(parsed(&body)["made_up"], json!([]));
    let made_up = at("srv/proc");
    std::fs::create_dir(&made_up).unwrap();
    std::fs::write(at("srv/proc/kcore"), "of 128 TiB").unwrap();
    let mountinfo = crate::disks::tests::paths_in(&top).mountinfo;
    std::fs::write(&mountinfo, format!("30 1 0:5 / {made_up} rw - proc proc rw\n")).unwrap();
    let (_, _, body) = call(socket, "POST", "/api/v1/plans/dry-run", &[], &document.to_string()).await;
    let counted = parsed(&body);
    assert_eq!(
        (&counted["files"], &counted["made_up"], &counted["other_disks"]),
        (&files, &json!([made_up]), &json!([])),
        "{counted}"
    );
    std::fs::remove_file(&mountinfo).unwrap();
    std::fs::remove_dir_all(&made_up).unwrap();
    let (status, _, _) = call(socket, "POST", &format!("/api/v1/plans/{id}/run"), &[], "").await;
    assert_eq!(status, 202);
    idle(&core).await;
    let restore = json!({"snapshot": "latest", "paths": srv, "into": "in_place", "existing": "replace"}).to_string();
    let path = format!("/api/v1/repos/{id}/restore/preview");
    let (status, _, body) = call(socket, "POST", &path, &[], &restore).await;
    assert_eq!(
        (status, parsed(&body)["untouched"].clone()),
        (200, json!([own])),
        "{}",
        parsed(&body)
    );
}

/// A file is found by a pattern that starts with a dash, which is no option of the engine.
#[tokio::test]
async fn a_name_that_starts_with_a_dash_is_found() {
    let dir = tempfile::tempdir().unwrap();
    let core = start(dir.path(), None, false).await;
    let store = &core.parts.store;
    std::fs::write(dir.path().join("data/-x.txt"), "x").unwrap();
    let disk = crate::store::tests::local_storage(store, dir.path(), "disk").await;
    let plan = crate::store::tests::plan_on(store, dir.path(), &disk, "main", json!({}))
        .await
        .id;
    let made = test_and_record(&core.parts, &plan, true).await;
    assert_eq!(made["state"], "ok");
    let (status, _, _) = call(&core.socket, "POST", &format!("/api/v1/plans/{plan}/run"), &[], "").await;
    assert_eq!(status, 202);
    idle(&core).await;
    let (status, _, body) = call(
        &core.socket,
        "GET",
        &format!("/api/v1/repos/{plan}/find?pattern=-x*"),
        &[],
        "",
    )
    .await;
    let found = parsed(&body);
    assert_eq!((status, found["found"].as_array().map(Vec::len)), (200, Some(1)), "{found}");
}

/// A configuration that is not found in a repository on a Google Drive, or cannot be read there, is looked for again once the
/// folders that are there twice are put together; on another cloud there is nothing more to look for.
#[tokio::test]
async fn a_configuration_is_looked_for_where_folders_are_there_twice() {
    let dir = tempfile::tempdir().unwrap();
    let cloud = dir.path().join("cloud");
    std::fs::create_dir(&cloud).unwrap();
    let mut store = store_in(dir.path());
    store.rclone = Arc::new(crate::rclone::tests::fake_rclone_reading(dir.path(), &cloud));
    let core = start_on(store, dir.path(), None, false, None).await;
    let twins = dir.path().join("cloud.twins");
    for (kind, looks) in [("drive", true), ("b2", false)] {
        let document = json!({"name": kind, "kind": "rclone", "rclone_type": kind});
        let storage = core.parts.store.save_storage(None, &document).await.unwrap().id;
        std::fs::write(&twins, "data/4f snapshots").unwrap();
        let asked = json!({"storage": storage, "path": "box/docs", "key": "global-key-123"}).to_string();
        let reauth = [(HEADER_REAUTH, "1")];
        let (status, _, body) = call(&core.socket, "POST", "/api/v1/recovery/restore", &reauth, &asked).await;
        assert!(status >= 400, "{}", parsed(&body));
        assert_eq!(twins.exists(), !looks, "{kind}");
        let said = core
            .parts
            .logs
            .since(0)
            .into_iter()
            .filter(|line| line.text.contains("data/4f, snapshots"));
        assert_eq!(said.count(), 1);
    }
}

/// With one snapshot whose file is damaged restic lists none, unless the others are named to it. They are listed, and that one is
/// named; files are found in them; who imports the repository sees them; and the configuration of a machine that was lost comes
/// back from there.
#[tokio::test]
async fn beside_a_damaged_snapshot_the_others_are_there() {
    let dir = tempfile::tempdir().unwrap();
    let core = start(dir.path(), None, false).await;
    let store = &core.parts.store;
    std::fs::create_dir_all(dir.path().join("data")).unwrap();
    std::fs::write(dir.path().join("data/a.txt"), "x").unwrap();
    let disk = crate::store::tests::local_storage(store, dir.path(), "disk").await;
    let plan = crate::store::tests::plan_on(store, dir.path(), &disk, "main", json!({}))
        .await
        .id;
    assert_eq!(test_and_record(&core.parts, &plan, true).await["state"], "ok");
    for _ in 0..2 {
        let (status, _, _) = call(&core.socket, "POST", &format!("/api/v1/plans/{plan}/run"), &[], "").await;
        assert_eq!(status, 202);
        idle(&core).await;
    }
    let list = format!("/api/v1/repos/{plan}/snapshots?refresh=1&meta=");
    let ask = async |path: String| {
        let (status, _, body) = call(&core.socket, "GET", &path, &[], "").await;
        assert_eq!(status, 200, "{}", parsed(&body));
        parsed(&body)
    };
    let all = ask(format!("{list}1")).await;
    assert!(all.get("damaged").is_none(), "{all}");
    let ids = |list: &Value| -> Vec<String> {
        let all = list.as_array().unwrap().iter();
        all.map(|one| one["id"].as_str().unwrap().to_string()).collect()
    };
    let [second, first] = ids(&all["snapshots"]).try_into().unwrap();
    let path = store.config().repo(&plan).unwrap().url.clone();
    let place = std::path::PathBuf::from(&path).join("damaged");
    std::fs::write(&place, &first).unwrap();
    let all = ask(format!("{list}1")).await;
    assert_eq!(
        (ids(&all["snapshots"]), &all["damaged"]),
        (vec![second.clone()], &json!([first[..8]]))
    );
    // The list that is kept says it too, and the list alone is as it was.
    let kept = ask(format!("/api/v1/repos/{plan}/snapshots?meta=1")).await;
    assert_eq!((&kept["damaged"], &kept["cached"]), (&json!([first[..8]]), &json!(true)));
    assert_eq!(ids(&ask(list.clone()).await), vec![second.clone()]);
    let found = ask(format!("/api/v1/repos/{plan}/find?pattern=a.txt")).await;
    assert_eq!(found["found"].as_array().map(Vec::len), Some(1), "{found}");
    // A file of the index that is listed and gone: who waits for the answer is told at once, and only once.
    let ghost = std::path::PathBuf::from(&path).join("ghost-index");
    std::fs::write(&ghost, "9").unwrap();
    let open = format!("/api/v1/repos/{plan}/ls?snapshot={second}&path=/");
    let (status, _, body) = call(&core.socket, "GET", &open, &[], "").await;
    assert_eq!(
        (status, &parsed(&body)["error"]),
        (502, &json!("index_gone")),
        "{}",
        parsed(&body)
    );
    assert_eq!(std::fs::read_to_string(&ghost).unwrap(), "8");
    std::fs::remove_file(&ghost).unwrap();
    // With one more that is damaged only that of the configuration is left, which is not listed.
    std::fs::write(&place, format!("{first} {second}")).unwrap();
    let all = ask(format!("{list}1")).await;
    assert_eq!(
        (ids(&all["snapshots"]).len(), &all["damaged"]),
        (0, &json!([first[..8], second[..8]]))
    );
    std::fs::write(&place, &first).unwrap();
    // On another machine, that knows nothing of it.
    let (other, name) = (tempfile::tempdir().unwrap(), std::path::Path::new(&path).file_name().unwrap());
    let new = start(other.path(), None, false).await;
    let copied = other.path().join("repos/disk").join(name);
    std::fs::create_dir_all(copied.parent().unwrap()).unwrap();
    let done = std::process::Command::new("cp")
        .arg("-a")
        .arg(&path)
        .arg(&copied)
        .status()
        .unwrap();
    assert!(done.success());
    let document = json!({"name": "Disk", "kind": "local", "location": copied.parent().unwrap()}).to_string();
    let (status, _, body) = call(&new.socket, "POST", "/api/v1/storages", &[], &document).await;
    assert_eq!(status, 201, "{}", parsed(&body));
    let storage = parsed(&body)["storage"]["id"].as_str().unwrap().to_string();
    let key = "global-key-123";
    let asked = json!({"path": name.to_str(), "password": key}).to_string();
    let probe = format!("/api/v1/storages/{storage}/repository");
    let (status, _, body) = call(&new.socket, "POST", &probe, &[], &asked).await;
    assert_eq!((status, &parsed(&body)["snapshots"]), (200, &json!(1)), "{}", parsed(&body));
    let asked = json!({"storage": storage, "path": name.to_str(), "key": key}).to_string();
    let reauth = [(HEADER_REAUTH, "1")];
    let (status, _, body) = call(&new.socket, "POST", "/api/v1/recovery/restore", &reauth, &asked).await;
    assert_eq!(status, 200, "{}", parsed(&body));
    assert!(new.parts.store.config().plan(&plan).is_some(), "{}", parsed(&body));
}

/// A link to a folder where the backup has the folder itself: a restore that keeps what is there would take it away. Its
/// preview says so, and not that of one that writes over what is there.
#[tokio::test]
async fn a_link_where_a_folder_goes_is_told_before() {
    let dir = tempfile::tempdir().unwrap();
    let core = start(dir.path(), None, false).await;
    let store = &core.parts.store;
    let at = |name: &str| dir.path().join("data").join(name);
    std::fs::create_dir_all(at("docs/notes")).unwrap();
    std::fs::write(at("docs/notes/n.txt"), "then").unwrap();
    let disk = crate::store::tests::local_storage(store, dir.path(), "disk").await;
    let folders = json!({"paths": [at("docs")]});
    let plan = crate::store::tests::plan_on(store, dir.path(), &disk, "main", folders)
        .await
        .id;
    assert_eq!(test_and_record(&core.parts, &plan, true).await["state"], "ok");
    let run = format!("/api/v1/plans/{plan}/run");
    assert_eq!(call(&core.socket, "POST", &run, &[], "").await.0, 202);
    idle(&core).await;
    std::fs::rename(at("docs/notes"), at("moved")).unwrap();
    std::os::unix::fs::symlink(at("moved"), at("docs/notes")).unwrap();
    for (existing, refused) in [("keep", true), ("newer", true), ("replace", false)] {
        let asked = json!({"snapshot": "latest", "paths": [at("docs")], "into": "in_place", "existing": existing});
        let path = format!("/api/v1/repos/{plan}/restore/preview");
        let (status, _, body) = call(&core.socket, "POST", &path, &[], &asked.to_string()).await;
        let told = parsed(&body);
        if refused {
            assert_eq!((status, &told["error"]), (502, &json!("in_the_way")), "{existing}: {told}");
            assert_eq!(
                told["problems"][0]["params"]["text"],
                json!(at("docs/notes")),
                "{existing}: {told}"
            );
        } else {
            assert_eq!((status, &told["error"]), (200, &Value::Null), "{existing}: {told}");
        }
    }
}

/// The preview of a rollback to a folder that had nothing in it says that nothing would be deleted, where there is something now.
#[tokio::test]
async fn a_rollback_to_nothing_is_told_before() {
    let dir = tempfile::tempdir().unwrap();
    let core = start(dir.path(), None, false).await;
    let store = &core.parts.store;
    let at = |name: &str| dir.path().join("data").join(name);
    std::fs::create_dir_all(at("docs/empty")).unwrap();
    std::fs::write(at("docs/n.txt"), "then").unwrap();
    let disk = crate::store::tests::local_storage(store, dir.path(), "disk").await;
    let folders = json!({"paths": [at("docs")]});
    let plan = crate::store::tests::plan_on(store, dir.path(), &disk, "main", folders)
        .await
        .id;
    assert_eq!(test_and_record(&core.parts, &plan, true).await["state"], "ok");
    let run = format!("/api/v1/plans/{plan}/run");
    assert_eq!(call(&core.socket, "POST", &run, &[], "").await.0, 202);
    idle(&core).await;
    let preview = async |folder: &str| {
        let asked = json!({"snapshot": "latest", "paths": [at(folder)], "into": "in_place", "existing": "rollback"});
        let path = format!("/api/v1/repos/{plan}/restore/preview");
        let (status, _, body) = call(&core.socket, "POST", &path, &[], &asked.to_string()).await;
        (status, parsed(&body))
    };
    assert_eq!(preview("docs/empty").await.0, 200);
    std::fs::write(at("docs/empty/since"), "x").unwrap();
    let (status, told) = preview("docs/empty").await;
    assert_eq!((status, &told["error"]), (502, &json!("restore_rollback_empty")), "{told}");
    assert_eq!(told["problems"][0]["params"]["text"], json!(at("docs/empty")), "{told}");
    let (status, told) = preview("docs").await;
    assert_eq!((status, &told["delete"]), (200, &json!(1)), "{told}");
}

/// The own key of a repository that was brought back without it is asked for: one made at random would open
/// nothing.
#[tokio::test]
async fn a_key_that_is_missing_is_not_made_up() {
    let dir = tempfile::tempdir().unwrap();
    let core = start(dir.path(), None, false).await;
    let store = &core.parts.store;
    let disk = crate::store::tests::local_storage(store, dir.path(), "disk").await;
    let plan = crate::store::tests::plan_on(store, dir.path(), &disk, "main", json!({}))
        .await
        .id;
    store.edit_config(|config| {
        config.plans[0].own_key = true;
        config.repos[0].own_key = true;
    });
    let path = format!("/api/v1/repos/{plan}/key");
    let (status, _, body) = call(
        &core.socket,
        "POST",
        &path,
        &[(HEADER_REAUTH, "1")],
        "{\"use_global\": false}",
    )
    .await;
    assert_eq!((status, parsed(&body)["error"].clone()), (400, json!("own_key_missing")));
}

/// A plan saved with other folders, or filters, is not compared with what the repository has, where nothing
/// is remembered of its backups; saved with another schedule, it is.
#[tokio::test]
async fn other_files_are_not_measured_by_the_repository() {
    let dir = tempfile::tempdir().unwrap();
    let core = start(dir.path(), None, false).await;
    let store = &core.parts.store;
    let disk = crate::store::tests::local_storage(store, dir.path(), "disk").await;
    let plan = crate::store::tests::plan_on(store, dir.path(), &disk, "main", json!({})).await;
    let kept = || store.history.get_meta(&format!("stood:{}", plan.id)).unwrap();
    let save = async |change: Value| {
        let mut document = serde_json::to_value(store.config().plan(&plan.id).unwrap()).unwrap();
        document.as_object_mut().unwrap().extend(change.as_object().unwrap().clone());
        let path = format!("/api/v1/plans/{}", plan.id);
        let (status, _, body) = call(&core.socket, "PUT", &path, &[], &document.to_string()).await;
        assert_eq!(status, 200, "{}", parsed(&body));
    };
    save(json!({"schedule": "0 5 * * *"})).await;
    assert_eq!(kept(), None);
    save(json!({"excludes": ["*.iso"]})).await;
    let stood: Value = serde_json::from_str(&kept().unwrap()).unwrap();
    assert_eq!(stood["files"], 0);
}

/// A repository made again where one was lost is a new one: it was never tested, and the configuration goes
/// into it with the next backup. It was said to be restorable, and had no configuration to bring back.
#[tokio::test]
async fn a_repository_made_again_starts_afresh() {
    let dir = tempfile::tempdir().unwrap();
    let core = start(dir.path(), None, false).await;
    let socket = &core.socket;
    let location = dir.path().join("repos/disk").to_string_lossy().into_owned();
    std::fs::create_dir_all(&location).unwrap();
    std::fs::create_dir_all(dir.path().join("data")).unwrap();
    std::fs::write(dir.path().join("data/a.txt"), "hello").unwrap();
    let document = json!({"name": "Disk", "kind": "local", "location": location}).to_string();
    let (_, _, body) = call(socket, "POST", "/api/v1/storages", &[], &document).await;
    let storage = parsed(&body)["storage"]["id"].as_str().unwrap().to_string();
    let data = dir.path().join("data").to_string_lossy().into_owned();
    let document = json!({"name": "R", "storage": storage, "path": "r", "paths": [data]}).to_string();
    let (_, _, body) = call(socket, "POST", "/api/v1/plans", &[], &document).await;
    let id = parsed(&body)["plan"]["id"].as_str().unwrap().to_string();
    let make = async |what: &str| {
        let (status, _, body) = call(socket, "POST", what, &[], "").await;
        assert_eq!(status, 202, "{what}: {}", parsed(&body));
        idle(&core).await;
    };
    let tested = async || {
        let status = parsed(&call(socket, "GET", "/api/v1/status", &[], "").await.2);
        status["plans"][0]["verified"].is_object()
    };
    let configurations = || {
        let text = std::fs::read_to_string(dir.path().join("repos/disk/r/repo.json")).unwrap();
        let repo: Value = serde_json::from_str(&text).unwrap();
        let all = repo["snapshots"].as_array().unwrap().clone();
        all.iter().filter(|one| one["tags"] == json!(["qr-config"])).count()
    };
    idle(&core).await;
    let (backup, verify) = (format!("/api/v1/plans/{id}/run"), format!("/api/v1/repos/{id}/verify"));
    make(&backup).await;
    make(&verify).await;
    assert!(tested().await);
    assert_eq!(configurations(), 1);
    std::fs::remove_dir_all(dir.path().join("repos/disk/r")).unwrap();
    let path = format!("/api/v1/repos/{id}/test");
    let (_, _, body) = call(socket, "POST", &path, &[], "").await;
    assert_eq!(parsed(&body)["code"], "repo_missing");
    assert!(tested().await, "it may be back");
    let (_, _, body) = call(socket, "POST", &path, &[], &json!({"create": true}).to_string()).await;
    assert_eq!(parsed(&body)["state"], "ok");
    idle(&core).await;
    assert!(!tested().await);
    make(&backup).await;
    assert_eq!(configurations(), 1);
}

/// The kit has the recovery key of the repository that a plan has now: of the one made where it was moved,
/// and of one that was there already. It had that of the first, which does not open them.
#[tokio::test]
async fn the_kit_follows_a_plan_that_is_moved() {
    let dir = tempfile::tempdir().unwrap();
    let core = start(dir.path(), None, false).await;
    let socket = &core.socket;
    let location = dir.path().join("repos/disk").to_string_lossy().into_owned();
    std::fs::create_dir_all(&location).unwrap();
    std::fs::create_dir_all(dir.path().join("data")).unwrap();
    let document = json!({"name": "Disk", "kind": "local", "location": location}).to_string();
    let (_, _, body) = call(socket, "POST", "/api/v1/storages", &[], &document).await;
    let storage = parsed(&body)["storage"]["id"].as_str().unwrap().to_string();
    let data = dir.path().join("data").to_string_lossy().into_owned();
    let at = |path: &str| json!({"name": "R", "storage": storage, "path": path, "paths": [data]}).to_string();
    let (_, _, body) = call(socket, "POST", "/api/v1/plans", &[], &at("first")).await;
    let id = parsed(&body)["plan"]["id"].as_str().unwrap().to_string();
    let mut keys = Vec::new();
    for (path, made) in [("first", 1), ("second", 2), ("first", 3), ("first", 3)] {
        let (status, _, body) = call(socket, "PUT", &format!("/api/v1/plans/{id}"), &[], &at(path)).await;
        assert_eq!(status, 200, "{}", parsed(&body));
        idle(&core).await;
        let (_, _, body) = call(socket, "POST", "/api/v1/recovery-kit", &[(HEADER_REAUTH, "1")], "").await;
        let repo = &parsed(&body)["repositories"][0];
        assert!(repo["url"].as_str().unwrap().ends_with(path));
        let key = repo["recovery_key"].as_str().unwrap().to_string();
        let place = core.parts.store.config().repo(&id).unwrap().clone();
        let mut target = core.parts.store.target(&place, None).unwrap();
        target.password.clone_from(&key);
        let never = CancellationToken::new();
        let opened = core.parts.restic.json(&target, &["cat", "config"], &never).await;
        assert!(opened.is_ok(), "{path}: the key of the kit does not open it");
        if !keys.contains(&key) {
            keys.push(key);
        }
        assert_eq!(keys.len(), made, "{path}");
    }
}

#[tokio::test]
async fn recovery_kit() {
    let dir = tempfile::tempdir().unwrap();
    let core = start(dir.path(), None, true).await;
    let socket = &core.socket;
    let reauth = [(HEADER_REAUTH, "1")];
    let location = dir.path().join("repos/disk").to_string_lossy().into_owned();
    std::fs::create_dir_all(&location).unwrap();
    let data = dir.path().join("data").to_string_lossy().into_owned();
    std::fs::create_dir_all(&data).unwrap();
    let document = json!({"name": "Disk", "kind": "local", "location": location}).to_string();
    let (_, _, body) = call(socket, "POST", "/api/v1/storages", &[], &document).await;
    let storage = parsed(&body)["storage"]["id"].as_str().unwrap().to_string();
    let document = json!({"name": "R", "storage": storage, "path": "r", "paths": [data]}).to_string();
    let (status, _, body) = call(socket, "POST", "/api/v1/plans", &[], &document).await;
    assert_eq!(status, 201, "{}", String::from_utf8_lossy(&body));
    let id = parsed(&body)["plan"]["id"].as_str().unwrap().to_string();
    // The new repository got its recovery key.
    idle(&core).await;
    let (_, _, body) = call(socket, "GET", "/api/v1/status", &[], "").await;
    let state = parsed(&body)["recovery_kit"].clone();
    assert_eq!(state, json!({"state": "unsaved", "missing_recovery_keys": []}));
    // The kit needs the password again.
    assert_eq!(call(socket, "POST", "/api/v1/recovery-kit", &[], "").await.0, 403);
    let (status, _, body) = call(socket, "POST", "/api/v1/recovery-kit", &reauth, "").await;
    assert_eq!(status, 200);
    let kit = parsed(&body);
    assert_eq!(kit["repositories"][0]["id"], id);
    let recovery_key = kit["repositories"][0]["recovery_key"].as_str().unwrap().to_string();
    assert_eq!(recovery_key.len(), keys::GENERATED_LENGTH);
    assert!(kit["created"].is_number());
    let saved = |fingerprint: &str| json!({"fingerprint": fingerprint}).to_string();
    assert_eq!(
        call(socket, "POST", "/api/v1/recovery-kit/saved", &[], &saved("0000"))
            .await
            .0,
        409
    );
    assert_eq!(call(socket, "POST", "/api/v1/recovery-kit/saved", &[], "{").await.0, 400);
    let fingerprint = kit["fingerprint"].as_str().unwrap();
    let (status, _, body) = call(socket, "POST", "/api/v1/recovery-kit/saved", &[], &saved(fingerprint)).await;
    assert_eq!((status, parsed(&body)["state"].clone()), (200, json!("saved")));
    // Asked again, the recovery key stays the one in the kit.
    let (status, _, body) = call(socket, "POST", &format!("/api/v1/repos/{id}/recovery"), &[], "").await;
    assert_eq!(status, 202, "{}", String::from_utf8_lossy(&body));
    idle(&core).await;
    assert_eq!(core.parts.store.vault().recovery_key(&id), recovery_key);
    // The recovery key opens the repository.
    let repo = core.parts.store.config().repo(&id).unwrap().clone();
    let mut target = core.parts.store.target(&repo, None).unwrap();
    target.password = recovery_key;
    let opened = core
        .parts
        .restic
        .run(
            &target,
            &["cat".into(), "config".into()],
            None,
            None,
            None,
            true,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(opened.exit_code, EXIT_OK);
    let audit: Vec<String> = core
        .parts
        .logs
        .since(0)
        .into_iter()
        .filter(|l| l.source == SOURCE_AUDIT)
        .map(|l| l.text)
        .collect();
    assert!(audit.iter().any(|l| l.contains("Recovery kit shown")));
    assert!(audit.iter().any(|l| l.contains("Recovery kit saved")));
    core.stop.cancel();
}

/// The restic console runs what is on its list on the plan's repositories, and refuses
/// the rest before anything is queued.
#[tokio::test]
async fn restic_console() {
    let dir = tempfile::tempdir().unwrap();
    let core = start(dir.path(), None, false).await;
    let socket = &core.socket;
    let location = dir.path().join("repos/disk").to_string_lossy().into_owned();
    std::fs::create_dir_all(&location).unwrap();
    let data = dir.path().join("data").to_string_lossy().into_owned();
    let document = json!({"name": "Disk", "kind": "local", "location": location}).to_string();
    let (_, _, body) = call(socket, "POST", "/api/v1/storages", &[], &document).await;
    let storage = parsed(&body)["storage"]["id"].as_str().unwrap().to_string();
    let document = json!({"name": "P", "storage": storage, "path": "p", "paths": [data]}).to_string();
    let (_, _, body) = call(socket, "POST", "/api/v1/plans", &[], &document).await;
    let plan = parsed(&body)["plan"]["id"].as_str().unwrap().to_string();
    idle(&core).await;
    let path = format!("/api/v1/plans/{plan}/command");
    let command = |args: Value| json!({"args": args}).to_string();
    let (status, _, body) = call(socket, "POST", &path, &[], &command(json!(["restic", "snapshots", "--json"]))).await;
    assert_eq!(status, 202, "{}", String::from_utf8_lossy(&body));
    let op = parsed(&body)["id"].as_i64().unwrap();
    idle(&core).await;
    let (_, _, body) = call(socket, "GET", &format!("/api/v1/operations/{op}"), &[], "").await;
    let record = parsed(&body);
    assert_eq!(record["kind"], "command", "{record}");
    assert_eq!(record["status"], SUCCESS, "{record}");
    assert_eq!(record["log"][1], "$ restic snapshots --json", "{record}");
    assert_eq!(record["log"][2], "[]", "the output, in the log");
    for (args, code) in [
        (json!(["restore", "latest", "--target", "/"]), "command_not_allowed"),
        (json!(["snapshots", "--password-command=sh"]), "flag_not_allowed"),
        (json!(["snapshots", "-o", "rclone.program=/bin/sh"]), "flag_not_allowed"),
        (json!(["cat", "masterkey"]), "argument_not_allowed"),
        (json!(["snapshots", "&", "touch", "/tmp/x"]), "argument_not_allowed"),
        (json!(["snapshots & touch /tmp/x"]), "argument_not_allowed"),
        // A word that is no text is refused, not left out.
        (json!(["snapshots", 7]), "argument_not_allowed"),
        (json!(["snapshots", ["--repo", "/x"]]), "argument_not_allowed"),
        (json!([]), "command_empty"),
    ] {
        let (status, _, body) = call(socket, "POST", &path, &[], &command(args.clone())).await;
        assert_eq!((status, parsed(&body)["error"].clone()), (400, json!(code)), "{args}");
    }
    // What changes the repository: only on the write path, behind the password.
    let tag = command(json!(["tag", "--add", "kept", "latest"]));
    let (status, _, body) = call(socket, "POST", &path, &[], &tag).await;
    assert_eq!((status, parsed(&body)["error"].clone()), (403, json!("reauth_required")));
    let write = format!("{path}/write");
    let (status, _, body) = call(socket, "POST", &write, &[], &tag).await;
    assert_eq!((status, parsed(&body)["error"].clone()), (403, json!("reauth_required")));
    let reauth = [(HEADER_REAUTH, "1")];
    let (status, _, body) = call(socket, "POST", &write, &reauth, &tag).await;
    assert_eq!(status, 202, "{}", String::from_utf8_lossy(&body));
    idle(&core).await;
    let (status, _, body) = call(socket, "POST", &write, &reauth, &command(json!(["key", "passwd"]))).await;
    assert_eq!((status, parsed(&body)["error"].clone()), (400, json!("argument_not_allowed")));
    let audit: Vec<String> = core
        .parts
        .logs
        .since(0)
        .into_iter()
        .filter(|l| l.source == SOURCE_AUDIT)
        .map(|l| l.text)
        .collect();
    assert!(
        audit
            .iter()
            .any(|l| l.contains(r#"restic ["tag", "--add", "kept", "latest"]"#)),
        "{audit:?}"
    );
    let elsewhere = json!({"args": ["snapshots"], "repo": "zzzz9999"}).to_string();
    assert_eq!(call(socket, "POST", &path, &[], &elsewhere).await.0, 404);
    assert_eq!(call(socket, "POST", &path, &[], "[").await.0, 400);
    assert_eq!(
        call(
            socket,
            "POST",
            "/api/v1/plans/zzzz9999/command",
            &[],
            &command(json!(["version"]))
        )
        .await
        .0,
        404
    );
    core.stop.cancel();
}

/// The extended log of an operation: a page of it, by where it begins, by who says the lines, by how much they matter and by
/// words in them; of the operations of a plan, or of its repositories, and for nobody who may not see them. It goes with its
/// operation.
#[tokio::test]
async fn the_extended_log_of_operations() {
    let dir = tempfile::tempdir().unwrap();
    let core = start(dir.path(), None, true).await;
    let (socket, store) = (&core.socket, &core.parts.store);
    std::fs::write(dir.path().join("data/a.txt"), "a").unwrap();
    let disk = local_storage(store, dir.path(), "disk").await;
    let one = plan_on(store, dir.path(), &disk, "one", json!({})).await.id;
    let two = plan_on(store, dir.path(), &disk, "two", json!({"name": "Two"})).await.id;
    let get = async |path: &str, headers: &[(&str, &str)]| {
        let (status, _, body) = call(socket, "GET", path, headers, "").await;
        (status, parsed(&body))
    };
    let run = async |path: String| {
        let (status, _, body) = call(socket, "POST", &path, &[], "").await;
        assert_eq!(status, 202, "{path}");
        idle(&core).await;
        parsed(&body)["id"].as_i64().unwrap()
    };
    for plan in [&one, &two] {
        let create = json!({"create": true}).to_string();
        let (status, ..) = call(socket, "POST", &format!("/api/v1/repos/{plan}/test"), &[], &create).await;
        assert_eq!(status, 200);
    }
    idle(&core).await;
    let backup = run(format!("/api/v1/plans/{one}/run")).await;
    let check = run(format!("/api/v1/repos/{one}/check")).await;
    let other = run(format!("/api/v1/plans/{two}/run")).await;

    let steps = async |query: &str| get(&format!("/api/v1/operations/{backup}/steps{query}"), &[]).await.1;
    let (texts, all) = (|page: &Value| page["steps"].clone(), steps("").await);
    let lines = all["steps"].as_array().unwrap();
    assert!(
        lines[0]["text"]
            .as_str()
            .unwrap()
            .starts_with(&format!("Backup #{backup} of ")),
        "{all}"
    );
    let has = |source: &str, begins: &str| {
        lines
            .iter()
            .any(|line| line["source"] == source && line["text"].as_str().unwrap().starts_with(begins))
    };
    assert!(has("restic", "Start: restic backup --json") && has("restic", "End: restic backup ended well"));
    assert!(all["more"] == false && all["levels"]["step"].as_u64() > Some(4), "{all}");
    let id = |at: usize| lines[at]["id"].as_i64().unwrap();
    let last = lines.len() - 1;
    for (query, wanted, more) in [
        ("?limit=2".to_string(), &lines[last - 1..], true),
        (format!("?limit=2&before={}", id(3)), &lines[1..3], true),
        (format!("?limit=2&before={}", id(2)), &lines[..2], false),
        (format!("?limit=2&after={}", id(0)), &lines[1..3], true),
        (format!("?after={}", id(last - 1)), &lines[last..], false),
        (format!("?after={}", id(last)), &[], false),
        ("?level=error".to_string(), &[], false),
        ("?words=STARTED%20BY".to_string(), &lines[..1], false),
        ("?words=STARTED%20BY&source=restic".to_string(), &[], false),
    ] {
        let page = steps(&query).await;
        assert_eq!((texts(&page), &page["more"]), (json!(wanted), &json!(more)), "{query}");
        // How many there are in all says whether another choice would show some.
        assert_eq!(page["levels"], all["levels"], "{query}");
    }
    let path = format!("/api/v1/operations/{backup}/steps");
    for wrong in ["?level=odd", "?after=x", "?before=x", "?limit=x"] {
        let (status, told) = get(&format!("{path}{wrong}"), &[]).await;
        // An error has its name, and its code for people.
        assert_eq!(
            (status, &told["error"], &told["number"]),
            (400, &json!("invalid_query"), &json!("QR-1015"))
        );
    }
    assert_eq!(get("/api/v1/operations/x/steps", &[]).await.0, 400);
    assert_eq!(get("/api/v1/operations/9999/steps", &[]).await.0, 404);
    // Who sees the operation sees them; a token kept to a plan only that one's.
    let token = [(HEADER_ROLES, "viewer"), (HEADER_PLANS, one.as_str())];
    assert_eq!(get(&path, &[(HEADER_ROLES, "viewer")]).await, (200, all.clone()));
    assert_eq!(get(&path, &token).await, (200, all.clone()));
    assert_eq!(get(&format!("/api/v1/operations/{other}/steps"), &token).await.0, 404);
    assert_eq!(get(&path, &[(HEADER_ROLES, "nobody")]).await.0, 403);

    // Those of a plan are its backups, or with all=1 whatever ran on its repositories.
    let ids = async |query: &str| {
        let list = get(&format!("/api/v1/operations?plan={one}{query}"), &[]).await.1;
        let ids = list.as_array().unwrap().iter().map(|op| op["id"].as_i64().unwrap());
        ids.collect::<Vec<_>>()
    };
    assert_eq!(ids("").await, [backup]);
    let of_it = ids("&all=1").await;
    assert!(of_it.starts_with(&[check, backup]) && !of_it.contains(&other), "{of_it:?}");
    assert_eq!(ids("&all=1&kind=check").await, [check]);

    let body = json!({"ids": [backup]}).to_string();
    let removed = call(socket, "POST", "/api/v1/operations/remove", &[], &body).await;
    assert_eq!(removed.0, 200);
    assert_eq!(get(&path, &[]).await.0, 404);
    let asked = crate::steps::tests::all_of(backup);
    assert_eq!(core.parts.engine.steps.page(&asked).unwrap()["steps"], json!([]));
    core.stop.cancel();
}

#[tokio::test]
async fn operations_removed_from_the_history() {
    let dir = tempfile::tempdir().unwrap();
    let core = start(dir.path(), None, true).await;
    let socket = &core.socket;
    let location = dir.path().join("repos/disk").to_string_lossy().into_owned();
    std::fs::create_dir_all(&location).unwrap();
    let data = dir.path().join("data").to_string_lossy().into_owned();
    let document = json!({"name": "Disk", "kind": "local", "location": location}).to_string();
    let (_, _, body) = call(socket, "POST", "/api/v1/storages", &[], &document).await;
    let storage = parsed(&body)["storage"]["id"].as_str().unwrap().to_string();
    let document = json!({"name": "P", "storage": storage, "path": "p", "paths": [data]}).to_string();
    let (_, _, body) = call(socket, "POST", "/api/v1/plans", &[], &document).await;
    let plan = parsed(&body)["plan"]["id"].as_str().unwrap().to_string();
    idle(&core).await;
    let (status, _, body) = call(socket, "POST", &format!("/api/v1/plans/{plan}/run"), &[], "").await;
    assert_eq!(status, 202);
    let backup = parsed(&body)["id"].as_i64().unwrap();
    idle(&core).await;
    let remove = |ids: Value| json!({"ids": ids}).to_string();
    for wrong in [remove(json!([])), remove(json!(["1"])), "{}".to_string(), "[".to_string()] {
        assert_eq!(
            call(socket, "POST", "/api/v1/operations/remove", &[], &wrong).await.0,
            400,
            "{wrong}"
        );
    }
    let too_many: Vec<i64> = (1..=501).collect();
    assert_eq!(
        call(socket, "POST", "/api/v1/operations/remove", &[], &remove(json!(too_many)))
            .await
            .0,
        400
    );
    let (status, _, body) = call(
        socket,
        "POST",
        "/api/v1/operations/remove",
        &[],
        &remove(json!([backup, backup, 9999])),
    )
    .await;
    assert_eq!((status, parsed(&body)), (200, json!({"removed": [backup]})));
    assert_eq!(
        call(socket, "GET", &format!("/api/v1/operations/{backup}"), &[], "").await.0,
        404
    );
    let (_, _, body) = call(socket, "POST", "/api/v1/operations/remove", &[], &remove(json!([backup]))).await;
    assert_eq!(parsed(&body), json!({"removed": []}));
    // A long removal names the first IDs and counts the rest.
    let many: Vec<i64> = (0..25)
        .map(|_| {
            core.parts
                .history
                .add(&crate::history::OpRow {
                    kind: BACKUP.into(),
                    plan: Some(plan.clone()),
                    repo: Some(plan.clone()),
                    trigger: "manual".into(),
                    status: crate::history::SUCCESS.into(),
                    ..Default::default()
                })
                .unwrap()
        })
        .collect();
    let (_, _, body) = call(socket, "POST", "/api/v1/operations/remove", &[], &remove(json!(many))).await;
    assert_eq!(parsed(&body)["removed"].as_array().unwrap().len(), 25);
    let audit: Vec<String> = core
        .parts
        .logs
        .since(0)
        .into_iter()
        .filter(|l| l.source == SOURCE_AUDIT)
        .map(|l| l.text)
        .collect();
    assert!(audit.iter().any(|l| l.ends_with(&format!("history: #{backup}"))), "{audit:?}");
    assert!(audit.iter().any(|l| l.ends_with("and 5 more")), "{audit:?}");
    // A repository gone is not created again by a test, only when asked.
    std::fs::remove_dir_all(dir.path().join("repos/disk/p")).unwrap();
    let test = format!("/api/v1/repos/{plan}/test");
    let (_, _, body) = call(socket, "POST", &test, &[], "").await;
    assert_eq!(parsed(&body)["code"], "repo_missing");
    assert_eq!(call(socket, "POST", &test, &[], "{").await.0, 400);
    let (_, _, body) = call(socket, "POST", &test, &[], &json!({"create": true}).to_string()).await;
    assert_eq!(parsed(&body)["state"], "ok", "{body:?}");
    assert!(dir.path().join("repos/disk/p/config").exists());
    // Asked again, nothing is created, and the audit says nothing was.
    let created = || {
        core.parts
            .logs
            .since(0)
            .into_iter()
            .filter(|l| l.source == SOURCE_AUDIT && l.text.starts_with("Repository "))
            .count()
    };
    let before = created();
    assert!(before >= 1);
    let (_, _, body) = call(socket, "POST", &test, &[], &json!({"create": true}).to_string()).await;
    assert_eq!(parsed(&body)["state"], "ok", "{body:?}");
    assert_eq!(created(), before);
    core.stop.cancel();
}

/// The hour that comes twice when the daylight saving time ends, and a machine in another time
/// zone: the snapshots go by when they were made, not by the text of it.
#[tokio::test]
async fn snapshots_go_by_the_instant_they_were_made() {
    let times = [
        ("aaaaaaaa", "2026-10-25T02:50:00.5+02:00"),
        ("bbbbbbbb", "2026-10-25T02:10:00.123456789+01:00"),
        ("cccccccc", "2026-10-25T01:20:00Z"),
        ("dddddddd", "2026-10-24T23:59:00-04:00"),
    ];
    let listed: Vec<Value> = times
        .iter()
        .map(|(id, time)| json!({"id": id.repeat(8), "short_id": id, "time": time, "hostname": "nas", "paths": [id]}))
        .collect();
    let found = repository_summary(&listed);
    assert_eq!((&found["first"], &found["last"]), (&json!(times[0].1), &json!(times[3].1)));
    assert_eq!(found["paths"], json!(["dddddddd"]), "of the newest");
    let mut newest_first = listed;
    newest_first.sort_by_cached_key(|s| std::cmp::Reverse(made_at(s)));
    let ids: Vec<_> = newest_first.iter().filter_map(|s| s["short_id"].as_str()).collect();
    assert_eq!(ids, ["dddddddd", "cccccccc", "bbbbbbbb", "aaaaaaaa"]);
    assert_eq!(made_at(&json!({"time": "yesterday"})), None);
}

#[test]
fn what_needs_the_password_again() {
    for path in [
        "/api/v1/key",
        "/api/v1/key/reveal",
        "/api/v1/repos/abcd1234/key",
        "/api/v1/recovery-kit",
        "/api/v1/recovery/restore",
        "/api/v1/state/export",
        STATE_IMPORT_PATH,
        "/api/v1/state/copies/state-20261211T001500Z/restore",
        "/api/v1/state/copies/state-20261211T001500Z-2/restore",
        "/api/v1/state/copies/state-20261211T001500Z",
        "/api/v1/repos/abcd1234/snapshots/unpin",
        "/api/v1/repos/abcd1234/snapshots/adopt",
    ] {
        assert!(REAUTH_PATHS.is_match(path), "{path}");
    }
    for path in [
        "/api/v1/state/copies",
        "/api/v1/state/export/x",
        "/api/v1/repos/abcd1234/snapshots/pin",
    ] {
        assert!(!REAUTH_PATHS.is_match(path), "{path}");
    }
}

/// A plan whose last backup had far fewer files, or none, or was on another disk, is as it is once
/// somebody saves it: of that folder alone. What a disk that is away had is not forgotten so.
#[tokio::test]
async fn a_save_takes_the_files_as_they_are() {
    let dir = tempfile::tempdir().unwrap();
    let core = start(dir.path(), None, false).await;
    let socket = &core.socket;
    for folder in ["repos/disk", "data"] {
        std::fs::create_dir_all(dir.path().join(folder)).unwrap();
    }
    let disk = crate::store::tests::local_storage(&core.parts.store, dir.path(), "disk").await;
    let plan = json!({"name": "Data", "storage": disk, "path": "main", "paths": [dir.path().join("data")]});
    let (status, _, body) = call(socket, "POST", "/api/v1/plans", &[], &plan.to_string()).await;
    assert_eq!(status, 201);
    let id = parsed(&body)["plan"]["id"].as_str().unwrap().to_string();
    let key = format!("stood:{id}");
    let stand = |point: &str| json!({"point": point, "source": "nas:/share", "uuid": ""});
    let told = |files: u64, folders: &[&str], waits: bool| {
        let on: serde_json::Map<String, Value> = folders.iter().map(|folder| ((*folder).to_string(), stand(folder))).collect();
        json!({"files": files, "on": on, "waits": waits})
    };
    let both = told(40, &["/srv/a", "/srv/b"], true);
    for (doubt, after) in [
        (Value::Null, both.clone()),
        (json!([]), told(0, &["/srv/a", "/srv/b"], false)),
        (json!(["/srv/a"]), told(0, &["/srv/b"], false)),
    ] {
        let mut before = both.clone();
        before["doubt"] = doubt.clone();
        core.parts.history.set_meta(&key, &before.to_string()).unwrap();
        let (status, ..) = call(socket, "PUT", &format!("/api/v1/plans/{id}"), &[], &plan.to_string()).await;
        assert_eq!(status, 200);
        let mut kept: Value = serde_json::from_str(&core.parts.history.get_meta(&key).unwrap().unwrap()).unwrap();
        // One that nobody was told of stays as it was written.
        if doubt.is_null() {
            kept.as_object_mut().unwrap().remove("doubt");
        }
        assert_eq!(kept, after, "{doubt}");
    }
}

/// A repository that is already in a storage is opened with its password, imported as
/// a plan with a key of its own, and its snapshots made the plan's when asked.
#[tokio::test]
async fn dry_run_of_a_plan() {
    let dir = tempfile::tempdir().unwrap();
    let core = start(dir.path(), None, false).await;
    let socket = &core.socket;
    let data = dir.path().join("data");
    std::fs::create_dir_all(data.join("docs/cache")).unwrap();
    std::fs::create_dir_all(data.join("photos")).unwrap();
    std::fs::write(data.join("docs/a.txt"), "12345").unwrap();
    std::fs::write(data.join("docs/cache/b.tmp"), "123").unwrap();
    std::fs::write(data.join("photos/c.jpg"), "1234567").unwrap();
    let at = |name: &str| data.join(name).to_string_lossy().into_owned();
    let dry = "/api/v1/plans/dry-run";
    // A draft: no name, no storage yet. Each folder counted, the one that is not there told.
    let draft = json!({"paths": [at("docs"), at("photos"), at("gone")]});
    let (status, _, body) = call(socket, "POST", dry, &[], &draft.to_string()).await;
    let found = parsed(&body);
    assert_eq!(status, 200, "{found}");
    assert_eq!((found["files"].clone(), found["bytes"].clone()), (json!(3), json!(15)));
    assert_eq!(found["folders"].as_array().unwrap().len(), 2);
    assert_eq!(
        found["folders"][0],
        json!({"path": at("docs"), "files": 2, "dirs": 2, "others": 0, "bytes": 8})
    );
    assert_eq!(found["missing"], json!([at("gone")]));
    assert_eq!(
        (found["errors"].clone(), found["truncated"].clone()),
        (json!(0), json!(false))
    );
    assert_eq!(found["links"], json!([]));
    // A folder that is a link would be backed up as a link alone: where it leads is told.
    std::os::unix::fs::symlink(at("photos"), at("pictures")).unwrap();
    let draft = json!({"paths": [at("docs"), at("pictures")]});
    let (_, _, body) = call(socket, "POST", dry, &[], &draft.to_string()).await;
    let found = parsed(&body);
    assert_eq!(
        found["links"],
        json!([{"path": at("pictures"), "to": at("photos")}]),
        "{found}"
    );
    // What the filters leave out is not counted.
    let draft = json!({"paths": [at("docs"), at("photos")], "excludes": ["*.tmp"]});
    let (_, _, body) = call(socket, "POST", dry, &[], &draft.to_string()).await;
    assert_eq!(
        (parsed(&body)["files"].clone(), parsed(&body)["bytes"].clone()),
        (json!(2), json!(12))
    );
    // Groups of patterns counted apart leave nothing out: each folder says how much they match, a
    // file that two of them match in the count of the two alone.
    let draft = json!({"paths": [at("docs"), at("photos")], "apart": {"caches": ["cache"], "temporary": ["*.tmp", "*.jpg"]}});
    let (status, _, body) = call(socket, "POST", dry, &[], &draft.to_string()).await;
    let found = parsed(&body);
    assert_eq!(
        (status, found["files"].clone(), found["bytes"].clone()),
        (200, json!(3), json!(15))
    );
    assert_eq!(
        found["folders"][0]["apart"],
        json!([{"names": ["caches", "temporary"], "files": 1, "bytes": 3}])
    );
    assert_eq!(
        found["folders"][1]["apart"],
        json!([{"names": ["temporary"], "files": 1, "bytes": 7}])
    );
    // A folder inside another one, whichever comes first, is backed up once: so is it counted.
    // One whose name only begins the same is another.
    std::fs::create_dir_all(data.join("docs-old")).unwrap();
    std::fs::write(data.join("docs-old/d.txt"), "1").unwrap();
    let draft = json!({"paths": [at("docs/cache"), at("docs"), at("docs-old")]});
    let (_, _, body) = call(socket, "POST", dry, &[], &draft.to_string()).await;
    let found = parsed(&body);
    assert_eq!(
        (found["files"].clone(), found["bytes"].clone()),
        (json!(3), json!(9)),
        "{found}"
    );
    let inside: Vec<&Value> = found["folders"].as_array().unwrap().iter().map(|f| &f["inside"]).collect();
    assert_eq!(inside, [&json!(at("docs")), &Value::Null, &Value::Null]);
    // Nothing was saved and no operation was started.
    assert!(core.parts.store.config().plans.is_empty());
    let (_, _, body) = call(socket, "GET", "/api/v1/operations", &[], "").await;
    assert_eq!(parsed(&body), json!([]));
    // Only an admin.
    for roles in ["viewer", "operator", "restorer"] {
        assert_eq!(
            call(socket, "POST", dry, &[(HEADER_ROLES, roles)], &draft.to_string())
                .await
                .0,
            403
        );
    }
    // Folders checked as a saved plan's are; none of this machine in a plan of a database.
    for (draft, code) in [
        (json!({}), "required"),
        (json!({"paths": ["/etc"]}), "path_outside_roots"),
        (json!({"paths": [at("docs")], "excludes": [""]}), "exclude_invalid"),
        (
            json!({"paths": [at("docs")], "iexcludes": ["photos[2024"]}),
            "exclude_invalid",
        ),
        (
            json!({"paths": [at("docs")], "apart": {"caches": ["!cache"]}}),
            "exclude_invalid",
        ),
        (json!({"database": {"kind": "postgres"}}), "dry_run_folders_only"),
    ] {
        let (status, _, body) = call(socket, "POST", dry, &[], &draft.to_string()).await;
        assert_eq!(
            (status, parsed(&body)["problems"][0]["code"].clone()),
            (400, json!(code)),
            "{draft}"
        );
    }
    let (status, _, body) = call(socket, "POST", dry, &[], &json!({"paths": [at("gone")]}).to_string()).await;
    assert_eq!(
        (status, parsed(&body)["problems"][0]["code"].clone()),
        (409, json!("paths_missing"))
    );
    // A link out of the roots is not followed.
    std::os::unix::fs::symlink("/etc", data.join("out")).unwrap();
    let (status, _, body) = call(socket, "POST", dry, &[], &json!({"paths": [at("out")]}).to_string()).await;
    assert_eq!(
        (status, parsed(&body)["problems"][0]["code"].clone()),
        (409, json!("path_outside_roots"))
    );
    // Out of time, with enough of it for a busy machine to begin: what was counted until then; one at a time.
    core.parts.turns.shorten(Duration::from_secs(20));
    std::fs::write(dir.path().join("scan-slow"), "").unwrap();
    let draft = json!({"paths": [at("docs")]}).to_string();
    let (first, second) = tokio::join!(call(socket, "POST", dry, &[], &draft), async {
        core.parts.turns.dry_run.taken().await;
        call(socket, "POST", dry, &[], &draft).await
    });
    assert_eq!((second.0, parsed(&second.2)["error"].clone()), (409, json!("dry_run_busy")));
    assert_eq!(
        (
            first.0,
            parsed(&first.2)["truncated"].clone(),
            parsed(&first.2)["files"].clone()
        ),
        (200, json!(true), json!(2))
    );
}

#[tokio::test]
async fn imports_a_repository() {
    let dir = tempfile::tempdir().unwrap();
    let core = start(dir.path(), None, false).await;
    let socket = &core.socket;
    let location = dir.path().join("repos/disk");
    std::fs::create_dir_all(location.join("old")).unwrap();
    let document = json!({"name": "Disk", "kind": "local", "location": location}).to_string();
    let (status, _, body) = call(socket, "POST", "/api/v1/storages", &[], &document).await;
    assert_eq!(status, 201);
    let storage = parsed(&body)["storage"]["id"].as_str().unwrap().to_string();
    // Made by restic alone, long before: two snapshots, one with a tag of the user's.
    std::fs::create_dir_all(dir.path().join("data")).unwrap();
    std::fs::write(dir.path().join("data/f.txt"), "content").unwrap();
    let data = dir.path().join("data").to_string_lossy().into_owned();
    let old = Target {
        url: location.join("old").to_string_lossy().into_owned(),
        password: "old-secret".into(),
        ..Target::default()
    };
    for args in [
        vec!["init"],
        vec!["backup", "--host=nas", "--", &data],
        vec!["backup", "--host=nas", "--tag=mine", "--", &data],
    ] {
        let args: Vec<String> = args.into_iter().map(str::to_string).collect();
        let made = core
            .parts
            .restic
            .run(&old, &args, None, None, None, false, &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(made.exit_code, 0, "{args:?}");
    }
    let probe = format!("/api/v1/storages/{storage}/repository");
    let ask = |path: &str, password: &str| json!({"path": path, "password": password}).to_string();
    // Only an admin; a path and a password; the right password; a repository there.
    for roles in ["viewer", "operator", "restorer"] {
        assert_eq!(
            call(socket, "POST", &probe, &[(HEADER_ROLES, roles)], &ask("old", "old-secret"))
                .await
                .0,
            403
        );
    }
    let (status, _, body) = call(socket, "POST", &probe, &[], &ask("", "old-secret")).await;
    assert_eq!((status, parsed(&body)["problems"][0]["field"].clone()), (400, json!("path")));
    let (status, _, body) = call(socket, "POST", &probe, &[], &ask("old", "")).await;
    assert_eq!(
        (status, parsed(&body)["problems"][0]["code"].clone()),
        (400, json!("required"))
    );
    // A password of more than one line is said as such, one too long with its limit.
    let (status, _, body) = call(socket, "POST", &probe, &[], &ask("old", "old-secret\n")).await;
    assert_eq!(
        (status, parsed(&body)["problems"][0]["code"].clone()),
        (400, json!("secret_multiline"))
    );
    let (status, _, body) = call(socket, "POST", &probe, &[], &ask("old", &"x".repeat(5000))).await;
    assert_eq!(
        (status, parsed(&body)["problems"][0].clone()),
        (
            400,
            json!({"field": "password", "code": "secret_invalid", "params": {"limit": crate::config::MAX_SECRET}})
        )
    );
    let (status, _, body) = call(socket, "POST", &probe, &[], &ask("old", "wrong")).await;
    assert_eq!((status, parsed(&body)["error"].clone()), (502, json!("repo_wrong_password")));
    let (status, _, body) = call(socket, "POST", &probe, &[], &ask("nothing", "old-secret")).await;
    assert_eq!((status, parsed(&body)["error"].clone()), (502, json!("repo_missing")));
    assert_eq!(
        call(socket, "POST", "/api/v1/storages/zzzz9999/repository", &[], &ask("old", "x"))
            .await
            .0,
        404
    );
    let (status, _, body) = call(socket, "POST", &probe, &[], &ask("old", "old-secret")).await;
    let found = parsed(&body);
    assert_eq!(status, 200, "{found}");
    assert_eq!(
        (found["snapshots"].clone(), found["hosts"].clone(), found["paths"].clone()),
        (json!(2), json!(["nas"]), json!([data]))
    );
    assert_eq!((found["plans"].clone(), found["config"].clone()), (json!(0), json!(false)));
    assert!(found["first"].as_str().unwrap() < found["last"].as_str().unwrap(), "{found}");
    // Imported: a plan with that password as its own key; the repository is not made anew.
    let plan = json!({"name": "Old", "storage": storage, "path": "old", "own_key": true, "password": "old-secret", "paths": [data], "retention": {"keep_last": 1, "keep_daily": 0, "keep_weekly": 0, "keep_monthly": 0}});
    let (status, _, body) = call(socket, "POST", "/api/v1/plans", &[], &plan.to_string()).await;
    let saved = parsed(&body);
    assert_eq!(status, 201, "{saved}");
    let id = saved["plan"]["id"].as_str().unwrap().to_string();
    assert_eq!(saved["tested"][&id]["state"], "ok", "{saved}");
    assert!(
        !core
            .parts
            .logs
            .since(0)
            .iter()
            .any(|l| l.text.contains("Repository Old created"))
    );
    let snapshots = format!("/api/v1/repos/{id}/snapshots");
    let listed = parsed(&call(socket, "GET", &snapshots, &[], "").await.2);
    assert_eq!(listed.as_array().unwrap().len(), 2, "{listed}");
    assert!(listed.as_array().unwrap().iter().all(|s| s["plan"].is_null()), "{listed}");
    // The folder is a plan's now: not imported a second time.
    let (status, _, body) = call(socket, "POST", &probe, &[], &ask("old", "old-secret")).await;
    assert_eq!(
        (status, parsed(&body)["problems"][0]["code"].clone()),
        (409, json!("repo_path_taken"))
    );
    // Its backups keep one; the two that were there are left alone.
    for _ in 0..2 {
        assert_eq!(call(socket, "POST", &format!("/api/v1/plans/{id}/run"), &[], "").await.0, 202);
        idle(&core).await;
    }
    let listed = parsed(&call(socket, "GET", &snapshots, &[], "").await.2);
    assert_eq!(
        listed.as_array().unwrap().iter().filter(|s| s["plan"].is_null()).count(),
        2,
        "{listed}"
    );
    assert_eq!(
        listed.as_array().unwrap().iter().filter(|s| s["plan"] == id.as_str()).count(),
        1,
        "{listed}"
    );
    // Adopted (the password again, an admin): the plan's, with the user's tag kept.
    let adopt = format!("/api/v1/repos/{id}/snapshots/adopt");
    let (status, _, body) = call(socket, "POST", &adopt, &[], "").await;
    assert_eq!((status, parsed(&body)["error"].clone()), (403, json!("reauth_required")));
    let operator = [(HEADER_ROLES, "operator"), (HEADER_REAUTH, "1")];
    assert_eq!(call(socket, "POST", &adopt, &operator, "").await.0, 403);
    let admin = [(HEADER_REAUTH, "1"), (HEADER_USER, "anna")];
    assert_eq!(call(socket, "POST", &adopt, &admin, "").await.0, 202);
    idle(&core).await;
    assert!(
        core.parts
            .logs
            .since(0)
            .iter()
            .any(|l| l.source == SOURCE_AUDIT && l.text.contains("made the plan's by \"anna\""))
    );
    let listed = parsed(&call(socket, "GET", &snapshots, &[], "").await.2);
    assert_eq!(listed.as_array().unwrap().len(), 3, "{listed}");
    assert!(
        listed.as_array().unwrap().iter().all(|s| s["plan"] == id.as_str()),
        "{listed}"
    );
    assert!(
        listed.as_array().unwrap().iter().any(|s| s["tags"] == json!(["mine"])),
        "{listed}"
    );
    assert_eq!(
        call(socket, "POST", "/api/v1/repos/zzzz9999/snapshots/adopt", &admin, "")
            .await
            .0,
        404
    );
}

#[tokio::test]
async fn a_broken_state_is_neither_copied_nor_exported() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("config.json"), "{nope").unwrap();
    let core = start(dir.path(), None, false).await;
    let socket = &core.socket;
    let reauth = [(HEADER_REAUTH, "1")];
    let export = json!({"passphrase": "a-long-passphrase-123"}).to_string();
    let (status, _, body) = call(socket, "POST", "/api/v1/state/export", &reauth, &export).await;
    assert_eq!((status, parsed(&body)["error"].clone()), (409, json!("config_broken")));
    let (status, _, body) = call(socket, "POST", "/api/v1/state/copies", &[], "").await;
    assert_eq!((status, parsed(&body)["error"].clone()), (409, json!("config_broken")));
    // Nor is a file of configuration as code put in its place, which would take what was there for nothing.
    let (file, declared) = ("/root/quickrest.yaml", &core.parts.declared);
    let document = json!({"version": 1, "settings": {"ui_mode": "basic"}});
    let checked = declared.check(&core.parts, file, &document, None);
    let applied = declared.once(&core.parts, file, &document, None).await;
    for told in [checked, applied] {
        assert_eq!(told["state"], "refused", "{told}");
        assert!(told["problems"][0].as_str().unwrap().contains("cannot be read"), "{told}");
    }
    assert_eq!(std::fs::read_to_string(dir.path().join("config.json")).unwrap(), "{nope");
    core.stop.cancel();
}

#[tokio::test]
async fn state_exported_imported_copied_and_restored() {
    let dir = tempfile::tempdir().unwrap();
    let core = start(dir.path(), None, true).await;
    let socket = &core.socket;
    let reauth = [(HEADER_REAUTH, "1")];
    let location = dir.path().join("repos/disk").to_string_lossy().into_owned();
    std::fs::create_dir_all(&location).unwrap();
    let data = dir.path().join("data").to_string_lossy().into_owned();
    let document = json!({"name": "Disk", "kind": "local", "location": location}).to_string();
    let (_, _, body) = call(socket, "POST", "/api/v1/storages", &[], &document).await;
    let storage = parsed(&body)["storage"]["id"].as_str().unwrap().to_string();
    let plan = |name: &str| json!({"name": name, "storage": storage, "path": name, "paths": [data]}).to_string();
    assert_eq!(call(socket, "POST", "/api/v1/plans", &[], &plan("first")).await.0, 201);
    idle(&core).await;
    // The export needs the password again, and a passphrase as long as a key.
    let export = |passphrase: &str, copy: Option<&str>| json!({"passphrase": passphrase, "copy": copy}).to_string();
    let long = "a long passphrase";
    assert_eq!(
        call(socket, "POST", "/api/v1/state/export", &[], &export(long, None)).await.0,
        403
    );
    let (status, _, body) = call(socket, "POST", "/api/v1/state/export", &reauth, &export("short", None)).await;
    assert_eq!((status, parsed(&body)["error"].clone()), (400, json!("passphrase_too_short")));
    assert_eq!(
        call(socket, "POST", "/api/v1/state/export", &reauth, &export("", None))
            .await
            .0,
        400
    );
    assert_eq!(call(socket, "POST", "/api/v1/state/export", &reauth, "{").await.0, 400);
    let (status, _, body) = call(socket, "POST", "/api/v1/state/export", &reauth, &export(long, None)).await;
    assert_eq!(status, 200);
    let sealed = parsed(&body);
    assert_eq!(sealed["format"], "quickrest-state-sealed");
    assert!(!String::from_utf8_lossy(&body).contains("global-key-123"));
    // A copy now, then a second plan.
    let (status, _, body) = call(socket, "GET", "/api/v1/state/copies", &[], "").await;
    assert_eq!((status, parsed(&body)["copies"].clone()), (200, json!([])));
    // Not while the state is being replaced.
    let hold = core.parts.engine.hold().await.unwrap();
    let (status, _, body) = call(socket, "POST", "/api/v1/state/copies", &[], "").await;
    assert_eq!((status, parsed(&body)["error"].clone()), (409, json!("state_changing")));
    drop(hold);
    let (status, _, body) = call(socket, "POST", "/api/v1/state/copies", &[], "").await;
    assert_eq!(status, 201);
    let manual = parsed(&body)["name"].as_str().unwrap().to_string();
    assert_eq!(call(socket, "POST", "/api/v1/plans", &[], &plan("second")).await.0, 201);
    idle(&core).await;
    assert_eq!(core.parts.store.config().plans.len(), 2);
    // The import needs the password again, the file and its passphrase.
    let import = |file: &Value, passphrase: &str| json!({"file": file, "passphrase": passphrase}).to_string();
    assert_eq!(
        call(socket, "POST", STATE_IMPORT_PATH, &[], &import(&sealed, long)).await.0,
        403
    );
    let cases = [
        (import(&json!("text"), long), 400, "state_invalid"),
        (import(&sealed, ""), 400, "passphrase_required"),
        (import(&sealed, "another passphrase"), 409, "passphrase_wrong"),
        (import(&json!({"format": "x"}), long), 409, "state_invalid"),
        ("[".to_string(), 400, "invalid_json"),
    ];
    for (body, status, code) in cases {
        let (got, _, answer) = call(socket, "POST", STATE_IMPORT_PATH, &reauth, &body).await;
        assert_eq!((got, parsed(&answer)["error"].clone()), (status, json!(code)), "{body}");
    }
    let (status, _, body) = call(socket, "POST", STATE_IMPORT_PATH, &reauth, &import(&sealed, long)).await;
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&body));
    let summary = parsed(&body);
    assert_eq!(summary["plans"], 1);
    let before = summary["before"].as_str().unwrap().to_string();
    assert_eq!(core.parts.store.config().plans.len(), 1);
    assert_eq!(core.parts.store.vault().global_password(), "global-key-123");
    let (_, _, body) = call(socket, "GET", "/api/v1/state/copies", &[], "").await;
    let list = parsed(&body)["copies"].clone();
    assert_eq!(list.as_array().unwrap().len(), 2);
    assert_eq!(list[0]["reason"], "before-import");
    assert_eq!(list[0]["plans"], 2);
    // The copy made before the import brings the second plan back, with its history.
    let restore = |name: &str| format!("/api/v1/state/copies/{name}/restore");
    let with_history = json!({"history": true}).to_string();
    assert_eq!(call(socket, "POST", &restore(&before), &[], "").await.0, 403);
    assert_eq!(
        call(socket, "POST", &restore("state-20200101T000000Z"), &reauth, "").await.0,
        404
    );
    assert_eq!(call(socket, "POST", &restore(&before), &reauth, "{").await.0, 400);
    let (status, _, body) = call(socket, "POST", &restore(&before), &reauth, &with_history).await;
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&body));
    assert_eq!(core.parts.store.config().plans.len(), 2);
    // A history that does not open stops the restore before anything changes.
    let copies = core.parts.store.copies();
    std::fs::write(copies.history_path(&manual).unwrap(), "not a database").unwrap();
    let (status, _, body) = call(socket, "POST", &restore(&manual), &reauth, &with_history).await;
    assert_eq!((status, parsed(&body)["error"].clone()), (409, json!("copy_history_invalid")));
    assert_eq!(core.parts.store.config().plans.len(), 2);
    // Without its history, a copy cannot bring one back; without asking, it does not need one.
    std::fs::remove_file(copies.history_path(&manual).unwrap()).unwrap();
    let (status, _, body) = call(socket, "POST", &restore(&manual), &reauth, &with_history).await;
    assert_eq!((status, parsed(&body)["error"].clone()), (409, json!("copy_has_no_history")));
    assert_eq!(call(socket, "POST", &restore(&manual), &reauth, "").await.0, 200);
    assert_eq!(core.parts.store.config().plans.len(), 1);
    // A copy can be taken away sealed, and removed.
    let (status, _, body) = call(socket, "POST", "/api/v1/state/export", &reauth, &export(long, Some(&manual))).await;
    assert_eq!(status, 200);
    let opened = recovery::unseal_as(&STATE_SEAL, &body, long).unwrap();
    assert_eq!(opened["reason"], "manual");
    let missing = export(long, Some("state-20200101T000000Z"));
    assert_eq!(call(socket, "POST", "/api/v1/state/export", &reauth, &missing).await.0, 404);
    let gone = format!("/api/v1/state/copies/{manual}");
    assert_eq!(call(socket, "DELETE", &gone, &[], "").await.0, 403);
    assert_eq!(call(socket, "DELETE", &gone, &reauth, "").await.0, 204);
    assert_eq!(call(socket, "DELETE", &gone, &reauth, "").await.0, 404);
    let audit: Vec<String> = core
        .parts
        .logs
        .since(0)
        .into_iter()
        .filter(|l| l.source == SOURCE_AUDIT)
        .map(|l| l.text)
        .collect();
    for line in [
        "State exported",
        "State copied",
        "State imported",
        "State brought back",
        "State copy removed",
    ] {
        assert!(audit.iter().any(|l| l.contains(line)), "{line}");
    }
    core.stop.cancel();
}

#[tokio::test]
async fn configuration_saved_and_restored() {
    let dir = tempfile::tempdir().unwrap();
    let core = start(dir.path(), None, true).await;
    let socket = &core.socket;
    let reauth = [(HEADER_REAUTH, "1")];
    let location = dir.path().join("repos/disk").to_string_lossy().into_owned();
    std::fs::create_dir_all(&location).unwrap();
    let data = dir.path().join("data").to_string_lossy().into_owned();
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(dir.path().join("data/a.txt"), "a").unwrap();
    let document = json!({"name": "Disk", "kind": "local", "location": location}).to_string();
    let (_, _, body) = call(socket, "POST", "/api/v1/storages", &[], &document).await;
    let storage = parsed(&body)["storage"]["id"].as_str().unwrap().to_string();
    let document = json!({"name": "Saved", "storage": storage, "path": "s", "paths": [data]}).to_string();
    let (_, _, body) = call(socket, "POST", "/api/v1/plans", &[], &document).await;
    let plan = parsed(&body)["plan"]["id"].as_str().unwrap().to_string();
    idle(&core).await;
    // PROTECT_SNAPSHOTS: the console changes nothing, even with the password.
    let tag = json!({"args": ["tag", "--add", "x", "latest"]}).to_string();
    let write = format!("/api/v1/plans/{plan}/command/write");
    let (status, _, body) = call(socket, "POST", &write, &[(HEADER_REAUTH, "1")], &tag).await;
    assert_eq!((status, parsed(&body)["error"].clone()), (403, json!("snapshots_protected")));
    // A backup saves the configuration; a second one, unchanged, does not again.
    for _ in 0..2 {
        call(socket, "POST", &format!("/api/v1/plans/{plan}/run"), &[], "").await;
        idle(&core).await;
    }
    let repo = core.parts.store.config().repo(&plan).unwrap().clone();
    let target = core.parts.store.target(&repo, None).unwrap();
    let cancel = CancellationToken::new();
    let all = core.parts.restic.json(&target, &["snapshots"], &cancel).await.unwrap();
    let saved: Vec<&Value> = all
        .as_array()
        .unwrap()
        .iter()
        .filter(|s| s["tags"].as_array().unwrap().contains(&json!(CONFIG_TAG)))
        .collect();
    assert_eq!(saved.len(), 1);
    // A restore test of the plan's newest snapshot shows in the status.
    let (status, _, _) = call(socket, "POST", &format!("/api/v1/repos/{plan}/verify"), &[], "").await;
    assert_eq!(status, 202);
    idle(&core).await;
    let (_, _, body) = call(socket, "GET", "/api/v1/status", &[], "").await;
    assert_eq!(parsed(&body)["plans"][0]["verified"]["files"], 1);
    // The page sees only the plan's snapshots.
    let (_, _, body) = call(socket, "GET", &format!("/api/v1/repos/{plan}/snapshots"), &[], "").await;
    assert_eq!(parsed(&body).as_array().unwrap().len(), 2);
    // Not on an install with plans.
    let restore = |storage: &str, path: &str, key: &str| json!({"storage": storage, "path": path, "key": key}).to_string();
    let (status, _, body) = call(
        socket,
        "POST",
        "/api/v1/recovery/restore",
        &reauth,
        &restore(&storage, "s", "global-key-123"),
    )
    .await;
    assert_eq!((status, parsed(&body)["error"].clone()), (409, json!("config_not_empty")));
    assert_eq!(call(socket, "DELETE", &format!("/api/v1/plans/{plan}"), &[], "").await.0, 200);
    // Without the password again, or with wrong values: refused.
    assert_eq!(
        call(socket, "POST", "/api/v1/recovery/restore", &[], &restore(&storage, "s", "k"))
            .await
            .0,
        403
    );
    for (body, code) in [
        (restore(&storage, "s", ""), "key_required"),
        (restore("zzzz9999", "s", "k"), "storage_unknown"),
        (restore(&storage, "../x", "k"), "repo_path_invalid"),
        (
            json!({"storage": storage, "path": "s", "key": "k", "keys": 1}).to_string(),
            "keys_invalid",
        ),
    ] {
        let (_, _, answer) = call(socket, "POST", "/api/v1/recovery/restore", &reauth, &body).await;
        assert_eq!(parsed(&answer)["error"], code, "{body}");
    }
    let (status, _, _) = call(
        socket,
        "POST",
        "/api/v1/recovery/restore",
        &reauth,
        &restore(&storage, "s", "wrong-key-0000"),
    )
    .await;
    assert_eq!(status, 502);
    std::fs::create_dir_all(dir.path().join("repos/disk/empty")).unwrap();
    let empty = core
        .parts
        .restic
        .run(
            &Target {
                url: format!("{location}/empty"),
                password: "global-key-123".into(),
                ..target.clone()
            },
            &["init".into()],
            None,
            None,
            None,
            false,
            &cancel,
        )
        .await
        .unwrap();
    assert_eq!(empty.exit_code, EXIT_OK);
    let (status, _, body) = call(
        socket,
        "POST",
        "/api/v1/recovery/restore",
        &reauth,
        &restore(&storage, "empty", "global-key-123"),
    )
    .await;
    assert_eq!(
        (status, parsed(&body)["error"].clone()),
        (404, json!("config_backup_missing"))
    );
    // Whether to pause the schedules is yes or no.
    let unclear = json!({"storage": storage, "path": "s", "key": "global-key-123", "paused": "yes"}).to_string();
    let (status, _, body) = call(socket, "POST", "/api/v1/recovery/restore", &reauth, &unclear).await;
    assert_eq!((status, parsed(&body)["error"].clone()), (400, json!("invalid_json")));
    // Restored: the plan is back, with its ID. Also where the machine that is no more left its
    // lock: nobody could unlock the repository from here, without a plan.
    let left = leave_lock(&dir.path().join("repos/disk/s"), 'a', 5);
    let (status, _, body) = call(
        socket,
        "POST",
        "/api/v1/recovery/restore",
        &reauth,
        &restore(&storage, "s", "global-key-123"),
    )
    .await;
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&body));
    assert!(left.exists());
    assert_eq!(parsed(&body)["plans"], 1);
    assert_eq!(parsed(&body)["own_keys_missing"], json!([]));
    assert_eq!(parsed(&body)["paused"], false);
    assert_eq!(core.parts.store.config().plan(&plan).unwrap().name, "Saved");
    assert_eq!(core.parts.store.vault().global_password(), "global-key-123");
    let audit: Vec<String> = core
        .parts
        .logs
        .since(0)
        .into_iter()
        .filter(|l| l.source == SOURCE_AUDIT)
        .map(|l| l.text)
        .collect();
    assert!(audit.iter().any(|l| l.contains("Configuration restored from Disk (s)")));
    core.stop.cancel();
}

/// A machine that was lost, and a new install with nothing on it but the file of the recovery kit.
struct Lost {
    /// The folder of both, with the repositories.
    dir: tempfile::TempDir,
    /// The core of now.
    core: Core,
    /// The kit, as its file holds it.
    kit: Value,
    /// The storages it had: disk, far, and Safe, a server that refuses deletions.
    storages: [String; 3],
    /// The plans it had: One on disk; Own on disk, with a key of its own; Two on far; Idle on Safe, never
    /// run; and Later on disk, made after the kit was saved.
    plans: [String; 5],
    /// The recovery key of One.
    recovery_key: String,
}

/// Save something that is no configuration where one is looked for, as from a machine, at a time ("now", or
/// one that restic takes).
async fn save_garbage(core: &Core, plan: &str, host: &str, time: &str) {
    let store = &core.parts.store;
    let target = store.target(store.config().repo(plan).unwrap(), None).unwrap();
    let (host, time) = (format!("--host={host}"), format!("--time={time}"));
    let arguments = [
        "backup",
        "--stdin",
        "--stdin-filename=quickrest-config.json",
        "--tag=qr-config",
        &host,
        &time,
    ];
    let (arguments, stop) = (arguments.map(String::from), CancellationToken::new());
    let made = core.parts.restic.run_input(&target, &arguments, b"{}".to_vec(), &stop).await;
    assert_eq!(made.unwrap().exit_code, EXIT_OK);
}

impl Lost {
    /// Have a machine with backups, whose configuration was saved last on far; then lose it.
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let core = start(dir.path(), None, true).await;
        std::fs::write(dir.path().join("data/a.txt"), "a").unwrap();
        let store = &core.parts.store;
        let (address, _) = crate::appendonly::tests::server(403).await;
        let safe = json!({"name": "Safe", "kind": "rest", "location": address, "append_only": true});
        let storages = [
            crate::store::tests::local_storage(store, dir.path(), "disk").await,
            crate::store::tests::local_storage(store, dir.path(), "far").await,
            store.save_storage(None, &safe).await.unwrap().id,
        ];
        let mut plans = Vec::new();
        let mut kit = Value::Null;
        for (name, storage) in [("One", 0), ("Own", 0), ("Two", 1), ("Idle", 2), ("Later", 0)] {
            if name == "Later" {
                let (_, _, body) = call(&core.socket, "POST", "/api/v1/recovery-kit", &[(HEADER_REAUTH, "1")], "").await;
                kit = parsed(&body);
            }
            let mut document = json!({"name": name, "storage": storages[storage], "path": name.to_lowercase(),
                "paths": [dir.path().join("data")]});
            if name == "Own" {
                document["own_key"] = json!(true);
                document["password"] = json!("own-key-123456");
            }
            let (status, _, body) = call(&core.socket, "POST", "/api/v1/plans", &[], &document.to_string()).await;
            assert_eq!(status, 201, "{}", String::from_utf8_lossy(&body));
            plans.push(parsed(&body)["plan"]["id"].as_str().unwrap().to_string());
            idle(&core).await;
        }
        // Another machine wrote there before.
        save_garbage(&core, &plans[2], "machine-of-before", "now").await;
        // Nor is it one of the same machine, on a day when its clock was wrong.
        save_garbage(&core, &plans[2], "testhost", "2096-01-01 00:00:00").await;
        for plan in [0, 2] {
            let run = format!("/api/v1/plans/{}/run", plans[plan]);
            assert_eq!(call(&core.socket, "POST", &run, &[], "").await.0, 202);
            idle(&core).await;
            // Later is in what was saved on disk alone.
            if plan == 0 {
                store.delete_plan(&plans[4]).await.unwrap();
            }
        }
        let recovery_key = store.vault().recovery_key(&plans[0]).to_string();
        let mut lost = Self {
            dir,
            core,
            kit,
            storages,
            plans: plans.try_into().unwrap(),
            recovery_key,
        };
        lost.again().await;
        lost
    }

    /// Another new install, as the first time.
    async fn again(&mut self) {
        self.core.stop.cancel();
        let folder = self.dir.path();
        for one in std::fs::read_dir(folder).unwrap().flatten() {
            if !one.path().is_dir() {
                std::fs::remove_file(one.path()).unwrap();
            }
        }
        self.core = start(folder, None, true).await;
        assert!(self.core.parts.store.config().storages.is_empty());
    }

    /// Bring the configuration back with a kit: the status, and the answer.
    async fn bring_back(&self, kit: &Value) -> (u16, Value) {
        let body = json!({"kit": kit}).to_string();
        let (status, _, body) = call(&self.core.socket, "POST", RECOVERY_PATH, &[(HEADER_REAUTH, "1")], &body).await;
        (status, parsed(&body))
    }

    /// A folder of the repositories.
    fn at(&self, path: &str) -> PathBuf {
        self.dir.path().join("repos").join(path)
    }

    /// The names of the plans of now.
    fn names(&self) -> Vec<String> {
        let config = self.core.parts.store.config();
        config.plans.iter().map(|plan| plan.name.clone()).collect()
    }
}

/// What an answer says of the places it could not read: which, and why.
fn unread(of: &Value) -> Vec<(String, String)> {
    let text = |value: &Value| value.as_str().unwrap().to_string();
    let all = of.as_array().unwrap().iter();
    let mut all: Vec<_> = all.map(|one| (text(&one["field"]), text(&one["code"]))).collect();
    all.sort();
    all
}

/// The recovery kit alone brings the configuration back: the one saved last, wherever that is, with every
/// key of the kit.
#[tokio::test]
async fn a_kit_brings_the_configuration_back() {
    let mut lost = Lost::new().await;
    let (status, done) = lost.bring_back(&lost.kit).await;
    assert_eq!(status, 200, "{done}");
    // That one was looked into, too, and has none.
    assert_eq!(
        (&done["plans"], &done["storages"], &done["unread"]),
        (&json!(4), &json!(3), &json!([]))
    );
    let from = &done["from"];
    assert_eq!(
        (&from["storage"], &from["path"], &from["host"]),
        (&json!("far"), &json!("two"), &json!("testhost"))
    );
    assert!(from["time"].as_str().unwrap().parse::<jiff::Timestamp>().is_ok());
    assert_eq!(lost.names(), ["One", "Own", "Two", "Idle"]);
    let (config, vault) = lost.core.parts.store.config_and_vault();
    // As they were, not as they were added to look.
    let ids: Vec<&String> = config.storages.iter().map(|storage| &storage.id).collect();
    assert_eq!(ids, lost.storages.iter().collect::<Vec<_>>());
    assert!(config.storages[2].append_only);
    let [one, own, two, never, _] = &lost.plans;
    assert_eq!(vault.key_of(own, true), "own-key-123456");
    assert_eq!(vault.recovery_key(one), lost.recovery_key);
    assert!([own, two, never].iter().all(|id| !vault.recovery_key(id).is_empty()));
    // It is the kit of this install too: nothing asks to save it again.
    assert_eq!(recovery::state(&config, &vault, "another-host")["state"], "saved");
    // With plans, never: the kit is not even read.
    for kit in [&lost.kit, &json!("no kit")] {
        let (status, refused) = lost.bring_back(kit).await;
        assert_eq!((status, &refused["error"]), (409, &json!("config_not_empty")));
    }

    // What cannot be looked into is told, and the last one of the others comes back.
    std::fs::rename(lost.at("far"), lost.at("away")).unwrap();
    lost.again().await;
    let (status, done) = lost.bring_back(&lost.kit).await;
    assert_eq!((status, &done["from"]["path"]), (200, &json!("one")), "{done}");
    assert_eq!(unread(&done["unread"]), [("far".to_string(), "storage_missing".to_string())]);
    assert_eq!(lost.names(), ["One", "Own", "Two", "Idle", "Later"]);
    // A plan was made after the kit was saved: that one is out of date.
    let (config, vault) = lost.core.parts.store.config_and_vault();
    assert_eq!(recovery::state(&config, &vault, "h")["state"], "outdated");
    std::fs::rename(lost.at("away"), lost.at("far")).unwrap();

    // A repository that stops answering does not keep the others waiting for ever, nor a whole server, whose
    // test takes longer than all of it. The answer does not wait for them as long: the work goes on, and the
    // log says what came of it.
    std::fs::write(lost.at("far/two/never-answers"), "").unwrap();
    lost.again().await;
    let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("http://{}/", silent.local_addr().unwrap());
    let mut kit = lost.kit.clone();
    let more = json!({"id": "silentst", "name": "Silent", "kind": "rest", "location": address, "rclone_type": "", "options": {}, "secrets": {}});
    kit["storages"].as_array_mut().unwrap().insert(0, more);
    let more = json!({"id": "silentre", "storage": "silentst", "url": format!("rest:{address}x"), "key": "global", "recovery_key": ""});
    kit["repositories"].as_array_mut().unwrap().insert(0, more);
    let (status, done) = lost.bring_back(&kit).await;
    assert_eq!((status, done), (202, json!({"running": true})));
    // The last thing it does is to save that the kit was put away; that save is over once another can be made.
    let store = &lost.core.parts.store;
    let began = Instant::now();
    while store.vault().kit_saved().is_empty() {
        assert!(began.elapsed() < Duration::from_secs(60));
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    store.set_kit_saved("another").await.unwrap();
    assert_eq!(lost.names(), ["One", "Own", "Two", "Idle", "Later"]);
    let said = lost
        .core
        .parts
        .logs
        .since(0)
        .into_iter()
        .map(|line| line.text)
        .collect::<Vec<_>>();
    for line in [
        "Looking for the configuration in far/two failed: test_timeout",
        "Looking for the configuration in Silent failed: test_timeout",
        "Configuration restored from disk (one)",
    ] {
        assert!(said.iter().any(|said| said.contains(line)), "{line}: {said:?}");
    }
    std::fs::remove_file(lost.at("far/two/never-answers")).unwrap();
    // Nor one whose configuration cannot be read.
    save_garbage(&lost.core, &lost.plans[2], "testhost", "now").await;
    lost.again().await;
    let (status, done) = lost.bring_back(&lost.kit).await;
    assert_eq!((status, &done["from"]["path"]), (200, &json!("one")), "{done}");
    assert_eq!(
        unread(&done["unread"]),
        [("far/two".to_string(), "config_backup_invalid".to_string())]
    );
    lost.core.stop.cancel();
}

/// A kit with which nothing is found leaves the install as it was, and the answer says why of each place.
#[tokio::test]
async fn a_kit_that_leads_nowhere_leaves_nothing() {
    let lost = Lost::new().await;
    let ask = async |status: u16, code: &str, kit: &Value| {
        let (told, answer) = lost.bring_back(kit).await;
        assert_eq!((told, answer["error"].as_str().unwrap()), (status, code), "{answer}");
        unread(answer.get("problems").unwrap_or(&json!([])))
    };
    for no_kit in [
        json!({"format": "x"}),
        json!(3),
        json!([]),
        json!({"format": "quickrest-recovery-kit", "version": 2}),
    ] {
        ask(400, "kit_invalid", &no_kit).await;
    }
    // The configuration is never in a repository with a key of its own. A kit may be large.
    let mut own_keys = lost.kit.clone();
    own_keys["repositories"]
        .as_array_mut()
        .unwrap()
        .retain(|one| one["key"] != "global");
    own_keys["more"] = json!("x".repeat(2 * MAX_BODY));
    ask(409, "kit_without_config", &own_keys).await;
    let mut no_key = lost.kit.clone();
    no_key["global_key"] = json!("");
    ask(409, "kit_without_config", &no_key).await;
    // Whether to pause the schedules is yes or no, here too.
    let unclear = json!({"kit": lost.kit, "paused": "yes"}).to_string();
    let (status, ..) = call(&lost.core.socket, "POST", RECOVERY_PATH, &[(HEADER_REAUTH, "1")], &unclear).await;
    assert_eq!(status, 400);

    // Saved before the key was changed.
    let why = |place: &str, code: &str| (place.to_string(), code.to_string());
    let wrong = |place: &str| why(place, "repo_wrong_password");
    let store = &lost.core.parts.store;
    let mut old = lost.kit.clone();
    old["global_key"] = json!("the-key-of-before");
    let told = ask(409, "kit_leads_nowhere", &old).await;
    assert_eq!(told, [wrong("Safe/idle"), wrong("disk/one"), wrong("far/two")]);
    assert!(store.config().storages.is_empty());
    // A storage that is here at the same place is the one used, and stays: here far, under another name, and
    // disk, which is a disk to plug in.
    let mut here = Vec::new();
    for (name, more) in [
        ("far", json!({"name": "Mine"})),
        ("disk", json!({"name": "Usb", "disk_uuid": "2f6c1b2e-9a7d"})),
    ] {
        let mut document = json!({"kind": "local", "location": lost.at(name)});
        document.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        here.push(store.save_storage(None, &document).await.unwrap().id);
    }
    let told = ask(409, "kit_leads_nowhere", &old).await;
    assert_eq!(told, [wrong("Mine/two"), wrong("Safe/idle"), why("Usb", "disk_absent")]);
    let ids = || store.config().storages.iter().map(|one| one.id.clone()).collect::<Vec<_>>();
    assert_eq!(ids(), here);
    // One that this install does not take, a repository that is gone, and one where no configuration was saved.
    let mut elsewhere = lost.kit.clone();
    elsewhere["storages"][0]["location"] = json!("/etc");
    std::fs::rename(lost.at("far/two"), lost.at("far/gone")).unwrap();
    let told = ask(409, "kit_leads_nowhere", &elsewhere).await;
    let expected = [
        why("Mine/two", "repo_missing"),
        why("Safe/idle", "config_backup_missing"),
        why("disk", "repo_outside_roots"),
    ];
    assert_eq!(told, expected);
    // Which folder it is, for who can open it on this machine; and how, in the terminal.
    let answer = lost.bring_back(&elsewhere).await.1;
    let closed = answer["problems"]
        .as_array()
        .unwrap()
        .iter()
        .find(|one| one["field"] == "disk")
        .unwrap();
    assert_eq!(closed["params"], json!({"path": "/etc"}));
    let said = crate::cli::error_text(&answer);
    assert!(
        said.ends_with("Root lets it in: sudo quickrest allow --restart --storage /etc"),
        "{said}"
    );
    assert_eq!(ids(), here);
    lost.core.stop.cancel();
}

/// The login of a server changed after the kit was saved, or its host key: the storage that is here as it is
/// now is looked into where the kit's is refused, and one of another server is not. Where the one here is
/// refused, as one that an attempt cut short left without its password, the kit's own is.
#[tokio::test]
async fn a_storage_with_the_login_of_now_is_used_in_the_place_of_the_kits() {
    let dir = tempfile::tempdir().unwrap();
    let core = start(dir.path(), None, true).await;
    let store = &core.parts.store;
    let server = |name: &str, host: &str, user: &str, pass: &str| json!({"name": name, "kind": "rclone", "location": "", "rclone_type": "sftp", "options": {"host": host, "user": user}, "secrets": {"pass": pass}});
    let kit = |user: &str| {
        let mut nas = server("Nas", "nas.lan", user, "x");
        nas["id"] = json!("oldnas00");
        json!({"format": recovery::KIT_FORMAT, "version": recovery::KIT_VERSION, "global_key": "global-key-123", "storages": [nas],
            "repositories": [{"id": "planplan", "storage": "oldnas00", "url": "rclone:oldnas00:docs", "key": "global", "recovery_key": ""}]})
    };
    let ask = async |kit: Value| {
        let body = json!({"kit": kit}).to_string();
        let (status, _, body) = call(&core.socket, "POST", RECOVERY_PATH, &[(HEADER_REAUTH, "1")], &body).await;
        assert_eq!((status, &parsed(&body)["error"]), (409, &json!("kit_leads_nowhere")));
        unread(&parsed(&body)["problems"])
    };
    let why = |place: &str, code: &str| vec![(place.to_string(), code.to_string())];
    let refused = why("Nas", "storage_auth");
    assert_eq!(ask(kit("refused")).await, refused);
    let mut here = Vec::new();
    for (name, host, user, pass, asked, told) in [
        ("Another", "other.lan", "me", "x", "refused", &refused),
        ("Refused too", "nas.lan", "refused-again", "x", "refused", &refused),
        ("Left behind", "nas.lan", "me", "wrong", "refused", &refused),
        (
            "Left behind",
            "nas.lan",
            "me",
            "wrong",
            "me",
            &why("Nas/docs", "repo_missing"),
        ),
        (
            "Nas now",
            "nas.lan",
            "me",
            "x",
            "refused",
            &why("Nas now/docs", "repo_missing"),
        ),
        ("Nas now", "nas.lan", "me", "x", "me", &why("Nas now/docs", "repo_missing")),
    ] {
        if store.config().storages.last().is_none_or(|last| last.name != name) {
            here.push(store.save_storage(None, &server(name, host, user, pass)).await.unwrap().id);
        }
        assert_eq!(&ask(kit(asked)).await, told, "{name}, {asked}");
        // The kit's is never left behind.
        let ids: Vec<String> = store.config().storages.iter().map(|one| one.id.clone()).collect();
        assert_eq!(ids, here);
    }
    core.stop.cancel();
}

/// The storage here that lets one in now gives its login to the one of the configuration at its place, whoever logged in
/// there then; of two at one place, to that of the same user, and else to none.
#[test]
fn whose_login_is_kept() {
    let storage = |id: &str, host: &str, user: &str| {
        let document = json!({"name": id, "kind": "rclone", "rclone_type": "sftp", "options": {"host": host, "user": user}});
        crate::config::storage_from_json(&document, id, None).unwrap()
    };
    let here = [storage("here0001", "nas.lan", "anna"), storage("here0002", "off.lan", "me")];
    let of = |back: &[Storage]| logins_of_now(&here.iter().collect::<Vec<_>>(), &json!(back));
    let pair = |back: &str, here: &str| (back.to_string(), here.to_string());
    let (ann, bob) = (storage("back0001", "nas.lan", "ann"), storage("back0002", "nas.lan", "bob"));
    let off = storage("back0003", "off.lan", "me");
    assert_eq!(
        of(&[ann.clone(), off.clone()]),
        [pair("back0001", "here0001"), pair("back0003", "here0002")]
    );
    assert_eq!(of(&[ann.clone(), bob, off.clone()]), [pair("back0003", "here0002")]);
    let anna = storage("back0004", "nas.lan", "anna");
    assert_eq!(of(&[ann, anna, off])[0], pair("back0004", "here0001"));
    assert!(of(&[storage("back0005", "nas.lan.example", "anna")]).is_empty() && of(&[]).is_empty());
}

#[tokio::test]
async fn storage_host_keys() {
    let dir = tempfile::tempdir().unwrap();
    let core = start(dir.path(), None, true).await;
    let socket = &core.socket;
    let key = crate::hostkeys::tests::sample("ssh-ed25519");
    let rsa = crate::hostkeys::tests::sample("ssh-rsa");
    let port = crate::hostkeys::tests::server(vec![rsa.clone(), key.clone()]).await;
    let ask = |body: Value| async move { call(socket, "POST", "/api/v1/host-keys", &[], &body.to_string()).await };
    // The key the server shows, to compare before trusting it: one, the ed25519 one.
    let (status, _, body) = ask(json!({"host": "127.0.0.1", "port": port.to_string()})).await;
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&body));
    let shown = parsed(&body);
    let keys = shown["keys"].as_str().unwrap().to_string();
    assert_eq!(keys, crate::hostkeys::to_option(std::slice::from_ref(&key)));
    assert_eq!(
        shown["list"],
        json!([{"kind": "ssh-ed25519", "sha256": crate::hostkeys::fingerprint(&key.blob)}])
    );
    // The port as a number too; pasted lines are written again.
    assert_eq!(ask(json!({"host": "127.0.0.1", "port": port})).await.0, 200);
    let pasted = format!(
        "nas.lan {keys} a comment\n{}",
        crate::hostkeys::to_option(std::slice::from_ref(&rsa))
    );
    let (status, _, body) = ask(json!({"text": pasted})).await;
    assert_eq!(status, 200);
    assert_eq!(parsed(&body)["list"].as_array().unwrap().len(), 2);
    // What is refused.
    let (status, _, body) = ask(json!({"text": "nas.lan"})).await;
    assert_eq!((status, parsed(&body)["error"].as_str()), (400, Some("host_key_invalid")));
    for bad in [
        json!({"host": "", "port": "22"}),
        json!({"host": "a b"}),
        json!({"host": "nas.lan", "port": "0"}),
        json!({"host": "nas.lan", "port": "70000"}),
        json!({"host": "nas.lan", "port": "ssh"}),
        json!({"host": "nas.lan", "port": -1}),
    ] {
        let (status, _, body) = ask(bad.clone()).await;
        assert_eq!(
            (status, parsed(&body)["error"].as_str()),
            (400, Some("location_invalid")),
            "{bad}"
        );
    }
    assert_eq!(ask(json!({})).await.0, 400);
    assert_eq!(ask(json!({"text": "x", "host": "nas.lan"})).await.0, 400);
    let empty = crate::hostkeys::tests::server(Vec::new()).await;
    let (status, _, body) = ask(json!({"host": "127.0.0.1", "port": empty})).await;
    assert_eq!((status, parsed(&body)["error"].as_str()), (502, Some("host_key_none")));
    // No connection: why, and the address it was for, as the page's text names it.
    let taken = tokio::net::TcpSocket::new_v4().unwrap();
    taken.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let closed = taken.local_addr().unwrap().port();
    let (status, _, body) = ask(json!({"host": "127.0.0.1", "port": closed})).await;
    let said = parsed(&body);
    assert_eq!((status, said["error"].as_str()), (502, Some("storage_refused")), "{said}");
    assert_eq!(said["params"]["address"], format!("127.0.0.1:{closed}"));
    assert_eq!(said["problems"][0]["params"], said["params"]);

    // Saved with the storage: in its options, shown with its fingerprint, written for rclone
    // in place of the known_hosts file.
    let document = json!({"name": "Nas", "kind": "rclone", "rclone_type": "sftp",
        "options": {"host": "nas.lan", "user": "u", "host_keys": format!("nas.lan {keys}")}});
    let (status, _, body) = call(socket, "POST", "/api/v1/storages", &[], &document.to_string()).await;
    assert_eq!(status, 201, "{}", String::from_utf8_lossy(&body));
    let id = parsed(&body)["storage"]["id"].as_str().unwrap().to_string();
    let config = parsed(&call(socket, "GET", "/api/v1/config", &[], "").await.2);
    let saved = config["storages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == id.as_str())
        .unwrap();
    assert_eq!(saved["options"]["host_keys"], keys.as_str());
    assert_eq!(
        saved["host_key_list"][0]["sha256"],
        crate::hostkeys::fingerprint(&key.blob).as_str()
    );
    let conf = std::fs::read_to_string(&core.parts.rclone.conf).unwrap();
    assert!(
        conf.contains(&format!("host_keys = {keys}\n")) && !conf.contains("known_hosts_file"),
        "{conf}"
    );
    // A key that is not one saves nothing.
    let mut broken = document.clone();
    broken["options"]["host_keys"] = json!("ssh-ed25519 AAAA");
    let (status, _, body) = call(socket, "PUT", &format!("/api/v1/storages/{id}"), &[], &broken.to_string()).await;
    let body = parsed(&body);
    assert_eq!(status, 400, "{body}");
    assert_eq!(
        (body["problems"][0]["field"].as_str(), body["problems"][0]["code"].as_str()),
        (Some("options.host_keys"), Some("host_key_invalid"))
    );
    // Without keys it goes back to the file.
    let mut none = document.clone();
    none["options"].as_object_mut().unwrap().remove("host_keys");
    let (status, _, _) = call(socket, "PUT", &format!("/api/v1/storages/{id}"), &[], &none.to_string()).await;
    assert_eq!(status, 200);
    let conf = std::fs::read_to_string(&core.parts.rclone.conf).unwrap();
    assert!(conf.contains("known_hosts_file = ") && !conf.contains("host_keys"), "{conf}");
    core.stop.cancel();
}

#[tokio::test]
async fn storage_certificates() {
    let dir = tempfile::tempdir().unwrap();
    let core = start(dir.path(), None, true).await;
    let socket = &core.socket;
    let (cert, key) = crate::certs::tests::self_signed("localhost");
    let address = crate::certs::tests::server(cert, key).await;
    // The certificate the server shows, to compare before trusting it.
    let (status, _, body) = call(
        socket,
        "POST",
        "/api/v1/certificates",
        &[],
        &json!({"address": address}).to_string(),
    )
    .await;
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&body));
    let shown = parsed(&body);
    let pem = shown["pem"].as_str().unwrap().to_string();
    assert_eq!(shown["certs"][0]["subject"], "Test server");
    assert_eq!(shown["certs"][0]["sha256"].as_str().unwrap().len(), 95);
    let (status, _, body) = call(
        socket,
        "POST",
        "/api/v1/certificates",
        &[],
        &json!({"pem": format!("x\n{pem}")}).to_string(),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(parsed(&body)["pem"], pem.as_str());
    let (status, _, body) = call(socket, "POST", "/api/v1/certificates", &[], "{\"pem\": \"x\"}").await;
    assert_eq!((status, parsed(&body)["error"].as_str()), (400, Some("cert_invalid")));
    let (status, _, body) = call(
        socket,
        "POST",
        "/api/v1/certificates",
        &[],
        "{\"address\": \"http://localhost:1/\"}",
    )
    .await;
    assert_eq!((status, parsed(&body)["error"].as_str()), (502, Some("cert_needs_https")));
    assert_eq!(call(socket, "POST", "/api/v1/certificates", &[], "{}").await.0, 400);
    assert_eq!(call(socket, "POST", "/api/v1/certificates", &[], "[").await.0, 400);

    // Without it the server is not trusted; with it, it is, and its file is written.
    let document = json!({"name": "Nas", "kind": "rest", "location": address});
    let (status, _, body) = call(socket, "POST", "/api/v1/storages", &[], &document.to_string()).await;
    assert_eq!(status, 201, "{}", String::from_utf8_lossy(&body));
    let id = parsed(&body)["storage"]["id"].as_str().unwrap().to_string();
    let (_, _, body) = call(socket, "POST", &format!("/api/v1/storages/{id}/test"), &[], "").await;
    assert_eq!(parsed(&body)["code"], "cert_untrusted", "{}", String::from_utf8_lossy(&body));
    let mut document = document;
    document["ca_cert"] = json!(pem);
    let (status, _, body) = call(socket, "PUT", &format!("/api/v1/storages/{id}"), &[], &document.to_string()).await;
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&body));
    let (_, _, body) = call(socket, "POST", &format!("/api/v1/storages/{id}/test"), &[], "").await;
    assert_eq!(parsed(&body)["state"], "ok", "{}", String::from_utf8_lossy(&body));
    let file = crate::certs::file_of(&core.parts.store.dir(), &id);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), pem);
    let (_, _, body) = call(socket, "GET", "/api/v1/config", &[], "").await;
    let config = parsed(&body);
    let saved = config["storages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == id.as_str())
        .unwrap()
        .clone();
    assert_eq!(saved["ca_certs"][0]["subject"], "Test server");
    assert!(saved["ca_certs"][0]["self_signed"].as_bool().unwrap());
    // Taken away: so is its file.
    document["ca_cert"] = json!("");
    assert_eq!(
        call(socket, "PUT", &format!("/api/v1/storages/{id}"), &[], &document.to_string())
            .await
            .0,
        200
    );
    assert!(!file.exists());
}

/// The compliance report, over the days asked for.
#[tokio::test]
async fn compliance_report() {
    let dir = tempfile::tempdir().unwrap();
    let core = start(dir.path(), None, true).await;
    let (status, _, body) = call(&core.socket, "GET", "/api/v1/report?days=90", &[], "").await;
    assert_eq!(status, 200);
    assert_eq!(parsed(&body)["days"], 90);
    for days in ["0", "366", "x"] {
        let (status, _, body) = call(&core.socket, "GET", &format!("/api/v1/report?days={days}"), &[], "").await;
        assert_eq!((status, parsed(&body)["error"].clone()), (400, json!("days_invalid")));
    }
    assert_eq!(
        parsed(&call(&core.socket, "GET", "/api/v1/report", &[], "").await.2)["days"],
        30
    );
    core.stop.cancel();
}

/// A REST server's test says whether it refuses deletions as its storage says.
#[tokio::test]
async fn storage_append_only() {
    let dir = tempfile::tempdir().unwrap();
    let core = start(dir.path(), None, true).await;
    let socket = &core.socket;
    let test = |address: String, append_only: bool| async move {
        let document = json!({"name": "Nas", "kind": "rest", "location": address, "append_only": append_only});
        let (status, _, body) = call(socket, "POST", "/api/v1/storages", &[], &document.to_string()).await;
        assert_eq!(status, 201, "{}", String::from_utf8_lossy(&body));
        let id = parsed(&body)["storage"]["id"].as_str().unwrap().to_string();
        let (_, _, body) = call(socket, "POST", &format!("/api/v1/storages/{id}/test"), &[], "").await;
        let answer = parsed(&body);
        (
            answer["state"].as_str().unwrap_or_default().to_string(),
            answer["code"].as_str().unwrap_or_default().to_string(),
        )
    };
    let (refuses, _) = crate::appendonly::tests::server(403).await;
    let (deletes, _) = crate::appendonly::tests::server(404).await;
    let (odd, _) = crate::appendonly::tests::server(500).await;
    assert_eq!(test(refuses.clone(), true).await.0, "ok");
    assert_eq!(test(deletes.clone(), false).await.0, "ok");
    assert_eq!(test(refuses, false).await.1, "append_only_unmarked");
    assert_eq!(test(deletes, true).await.1, "append_only_refuted");
    assert_eq!(test(odd.clone(), true).await.1, "append_only_unknown");
    assert_eq!(test(odd, false).await.0, "ok");
    // What restic's rest-server answers when it deletes a file that is not there.
    let (done, _) = crate::appendonly::tests::server(200).await;
    assert_eq!(test(done.clone(), false).await.0, "ok");
    assert_eq!(test(done, true).await.1, "append_only_refuted");
    // A login the server refuses fails the test, marked or not.
    let (locked, _) = crate::appendonly::tests::server(401).await;
    assert_eq!(test(locked.clone(), false).await.1, "storage_auth");
    assert_eq!(test(locked, true).await.1, "storage_auth");
    core.stop.cancel();
}

/// The test of a storage whose server cannot be reached says why, and where, when it is
/// saved, tested again, and in the configuration the page reads.
#[tokio::test]
async fn a_storage_out_of_reach_says_why_and_where() {
    let dir = tempfile::tempdir().unwrap();
    let core = start(dir.path(), None, true).await;
    let socket = &core.socket;
    let document = json!({"name": "Far", "kind": "rclone", "rclone_type": "sftp",
        "options": {"host": "noanswer.lan", "port": "2222", "user": "u"}});
    let (status, _, body) = call(socket, "POST", "/api/v1/storages", &[], &document.to_string()).await;
    assert_eq!(status, 201, "{}", String::from_utf8_lossy(&body));
    let body = parsed(&body);
    let id = body["storage"]["id"].as_str().unwrap().to_string();
    let expected = (
        json!("failed"),
        json!("storage_no_answer"),
        json!({"address": "noanswer.lan:2222"}),
    );
    let said = |tested: &Value| (tested["state"].clone(), tested["code"].clone(), tested["params"].clone());
    assert_eq!(said(&body["tested"]), expected, "{body}");
    let (_, _, again) = call(socket, "POST", &format!("/api/v1/storages/{id}/test"), &[], "").await;
    assert_eq!(said(&parsed(&again)), expected);
    let (_, _, config) = call(socket, "GET", "/api/v1/config", &[], "").await;
    assert_eq!(said(&parsed(&config)["storages"][0]["tested"]), expected);
    // Refused, or a name not found: the same, with their own words.
    let document = json!({"name": "Far", "kind": "rclone", "rclone_type": "sftp",
        "options": {"host": "refused.lan", "user": "u"}});
    let (_, _, body) = call(socket, "PUT", &format!("/api/v1/storages/{id}"), &[], &document.to_string()).await;
    assert_eq!(
        said(&parsed(&body)["tested"]),
        (
            json!("failed"),
            json!("storage_refused"),
            json!({"address": "refused.lan:22"})
        )
    );
    let document = json!({"name": "Far", "kind": "rclone", "rclone_type": "sftp",
        "options": {"host": "nohost.lan", "user": "u"}});
    let (_, _, body) = call(socket, "PUT", &format!("/api/v1/storages/{id}"), &[], &document.to_string()).await;
    assert_eq!(
        said(&parsed(&body)["tested"]),
        (
            json!("failed"),
            json!("storage_host_unknown"),
            json!({"address": "nohost.lan"})
        )
    );
    // A REST server, over http or https: the same, without rclone.
    for (name, location, code, address) in [
        ("Rest", "http://127.0.0.1:1/", "storage_refused", "127.0.0.1:1"),
        ("Rest tls", "https://127.0.0.1:1/", "storage_refused", "127.0.0.1:1"),
        (
            "Rest named",
            "http://nothing-here.invalid:8000/",
            "storage_host_unknown",
            "nothing-here.invalid",
        ),
    ] {
        let document = json!({"name": name, "kind": "rest", "location": location});
        let (status, _, body) = call(socket, "POST", "/api/v1/storages", &[], &document.to_string()).await;
        assert_eq!(status, 201, "{}", String::from_utf8_lossy(&body));
        let expected = (json!("failed"), json!(code), json!({"address": address}));
        assert_eq!(said(&parsed(&body)["tested"]), expected, "{location}");
    }
    // So does the fetch of a server's certificate, with what the system said.
    let asked = json!({"address": "https://127.0.0.1:1/"}).to_string();
    let (status, _, body) = call(socket, "POST", "/api/v1/certificates", &[], &asked).await;
    let body = parsed(&body);
    assert_eq!((status, body["error"].as_str()), (502, Some("storage_refused")), "{body}");
    assert_eq!(body["params"]["address"], "127.0.0.1:1");
    assert!(body["params"]["text"].as_str().unwrap().contains("refused"), "{body}");
    assert_eq!(body["problems"][0]["params"], body["params"]);
}

/// A key made for one bucket is not shown the others: the test of its storage says so, and so does the list of
/// its folders, until a plan is there in the bucket; from then on that tells that it works. Nor may it make
/// one: the repository is made in the bucket as it is.
#[tokio::test]
async fn a_key_of_one_bucket_works_and_is_told_so() {
    let dir = tempfile::tempdir().unwrap();
    let core = start(dir.path(), None, true).await;
    let socket = &core.socket;
    let data = dir.path().join("data").to_string_lossy().into_owned();
    std::fs::create_dir_all(&data).unwrap();
    let document = json!({"name": "Mine", "kind": "rclone", "rclone_type": "s3",
        "options": {"provider": "Other", "endpoint": "https://closed-backups.lan"}});
    let (status, _, body) = call(socket, "POST", "/api/v1/storages", &[], &document.to_string()).await;
    let body = parsed(&body);
    assert_eq!(status, 201, "{body}");
    let id = body["storage"]["id"].as_str().unwrap().to_string();
    let said = |tested: &Value| (tested["state"].clone(), tested["code"].clone(), tested["params"].clone());
    let refused = (json!("failed"), json!("storage_not_shown"), Value::Null);
    assert_eq!(said(&body["tested"]), refused);
    let folders = async |path: &str| {
        let (status, _, body) = call(socket, "GET", &format!("/api/v1/storages/{id}/folders?path={path}"), &[], "").await;
        (status, parsed(&body))
    };
    assert_eq!(
        folders("").await,
        (
            400,
            json!({"error": "storage_not_shown", "number": "QR-3009", "problems": []})
        )
    );
    assert_eq!(folders("backups").await.0, 200);
    assert_eq!(
        folders("photos").await.1,
        json!({"error": "storage_missing", "number": "QR-3008", "problems": []})
    );
    // Of the plan the repository answers, so the storage is tested again, in its bucket.
    let makes_none = dir.path().join("makes-no-bucket");
    std::fs::write(&makes_none, "").unwrap();
    let plan = async |name: &str, bucket: &str| {
        let document = json!({"name": name, "storage": id, "path": format!("{bucket}/{name}"), "paths": [data]});
        let (status, _, body) = call(socket, "POST", "/api/v1/plans", &[], &document.to_string()).await;
        let body = parsed(&body);
        assert_eq!(status, 201, "{body}");
        body["tested"][body["plan"]["id"].as_str().unwrap()].clone()
    };
    let as_it_is = || {
        core.parts
            .logs
            .since(0)
            .iter()
            .filter(|line| line.text == BUCKET_AS_IT_IS)
            .count()
    };
    assert_eq!((plan("Docs", "backups").await["state"].clone(), as_it_is()), (json!("ok"), 1));
    // What goes wrong then is what is told; and what is no matter of the bucket is not tried a second time.
    let failed = |tested: Value, why: &str| {
        assert_eq!(
            (&tested["code"], &tested["params"]["text"]),
            (&json!("repo_init_failed"), &json!(why))
        );
    };
    std::fs::write(&makes_none, "Fatal: the key may write nothing").unwrap();
    failed(plan("Read", "backups").await, "the key may write nothing");
    assert_eq!(as_it_is(), 2);
    let says = dir.path().join("says-init");
    std::fs::write(&says, "Fatal: repository already contains keys").unwrap();
    failed(plan("Half", "backups").await, "repository already contains keys");
    assert_eq!(as_it_is(), 2);
    std::fs::remove_file(&says).unwrap();
    let of = async || {
        let (_, _, config) = call(socket, "GET", "/api/v1/config", &[], "").await;
        parsed(&config)["storages"][0].clone()
    };
    let shown = of().await;
    assert_eq!(
        (&shown["tested"]["state"], &shown["first_folder"]),
        (&json!("ok"), &json!("bucket"))
    );
    let (_, _, again) = call(socket, "POST", &format!("/api/v1/storages/{id}/test"), &[], "").await;
    assert_eq!(parsed(&again)["state"], "ok");
    // With the key of a bucket that is gone, what is said is of the top again.
    let changed = json!({"name": "Mine", "kind": "rclone", "rclone_type": "s3",
        "options": {"provider": "Other", "endpoint": "https://closed-photos.lan"}});
    let (_, _, body) = call(socket, "PUT", &format!("/api/v1/storages/{id}"), &[], &changed.to_string()).await;
    assert_eq!(said(&parsed(&body)["tested"]), refused);
    // In a bucket that is not there nothing is tried a second time.
    let nowhere = plan("Letters", "backups").await;
    assert_eq!((nowhere["code"].clone(), as_it_is()), (json!("bucket_missing"), 2));
    core.stop.cancel();
}

/// Where the first folder is a bucket or a share, a repository in one that is not there says so, whether its
/// creation fails or restic goes on trying; one that could not be made for another reason says what was said.
#[tokio::test]
async fn a_repository_in_no_bucket_or_share_says_so() {
    let dir = tempfile::tempdir().unwrap();
    let core = start(dir.path(), None, true).await;
    let socket = &core.socket;
    let data = dir.path().join("data").to_string_lossy().into_owned();
    std::fs::create_dir_all(&data).unwrap();
    let mut ids = Vec::new();
    for document in [
        json!({"name": "S3", "kind": "rclone", "rclone_type": "s3", "options": {"provider": "Other", "endpoint": "https://tops-backups.lan"}}),
        json!({"name": "Nas", "kind": "rclone", "rclone_type": "smb", "options": {"host": "tops-media.lan", "user": "u"}}),
        json!({"name": "Ssh", "kind": "rclone", "rclone_type": "sftp", "options": {"host": "tops-home.lan", "user": "u"}}),
    ] {
        let (status, _, body) = call(socket, "POST", "/api/v1/storages", &[], &document.to_string()).await;
        let body = parsed(&body);
        assert_eq!((status, &body["tested"]["state"]), (201, &json!("ok")), "{body}");
        ids.push(body["storage"]["id"].as_str().unwrap().to_string());
    }
    let made = async |name: &str, storage: &str, path: &str| {
        let document = json!({"name": name, "storage": storage, "path": path, "paths": [data]});
        let (status, _, body) = call(socket, "POST", "/api/v1/plans", &[], &document.to_string()).await;
        let body = parsed(&body);
        assert_eq!(status, 201, "{body}");
        let tested = body["tested"][body["plan"]["id"].as_str().unwrap()].clone();
        (tested["code"].clone(), tested["params"].clone())
    };
    let refuses = dir.path().join("says-init");
    let said = "rclone: 2026/12/27 19:15:26 ERROR : Create repo failed to Mkdir: the key may not do that\nFatal: create repository failed";
    std::fs::write(&refuses, said).unwrap();
    assert_eq!(
        made("One", &ids[0], "documents").await,
        (json!("bucket_missing"), json!({"name": "documents"}))
    );
    assert_eq!(
        made("Two", &ids[0], "backups/two").await,
        (json!("repo_init_failed"), json!({"text": "the key may not do that"}))
    );
    // Where any folder will do, that the first one is not there says nothing.
    assert_eq!(
        made("Any", &ids[2], "documents").await,
        (json!("repo_init_failed"), json!({"text": "the key may not do that"}))
    );
    std::fs::remove_file(&refuses).unwrap();
    // A share that is not there is tried again and again by restic, which says nothing meanwhile.
    std::fs::write(dir.path().join("cat-slow"), "40").unwrap();
    let started = std::time::Instant::now();
    assert_eq!(
        made("Three", &ids[1], "documents/three").await,
        (json!("share_missing"), json!({"name": "documents"}))
    );
    // Nor does it say anything of a login that is refused.
    let changed = json!({"name": "Nas", "kind": "rclone", "rclone_type": "smb", "options": {"host": "tops-media.lan", "user": "refused"}});
    let (_, _, body) = call(
        socket,
        "PUT",
        &format!("/api/v1/storages/{}", ids[1]),
        &[],
        &changed.to_string(),
    )
    .await;
    assert_eq!(parsed(&body)["tested"]["code"], "storage_auth");
    assert_eq!(
        made("Four", &ids[1], "media/four").await,
        (json!("storage_auth"), Value::Null)
    );
    assert!(started.elapsed() < Duration::from_secs(40), "{:?}", started.elapsed());
    core.stop.cancel();
}

/// A test that takes too long tells what was said until then.
#[tokio::test]
async fn a_test_that_takes_too_long_tells_what_was_said() {
    let dir = tempfile::tempdir().unwrap();
    let core = start(dir.path(), None, true).await;
    let disk = crate::store::tests::local_storage(&core.parts.store, dir.path(), "disk").await;
    let document = json!({"name": "Docs", "storage": disk, "path": "docs", "paths": [dir.path().join("data")]});
    let (status, _, body) = call(&core.socket, "POST", "/api/v1/plans", &[], &document.to_string()).await;
    assert_eq!(status, 201);
    let plan = parsed(&body)["plan"]["id"].as_str().unwrap().to_string();
    let waits = dir.path().join("cat-waits");
    std::fs::write(
        &waits,
        "rclone: 2026/12/27 19:23:20 ERROR : config: update stor: 553 \"No.\"\nSave(<config>) returned error",
    )
    .unwrap();
    let ended = async || run_test(&core.parts, &plan, false, Duration::from_secs(3)).await;
    let failure = ended().await.unwrap_err();
    assert_eq!(
        (failure.code.as_str(), failure.params),
        ("test_timeout", json!({"text": "update stor: 553 \"No.\""}))
    );
    let logged = core
        .parts
        .logs
        .since(0)
        .into_iter()
        .filter(|line| line.text.starts_with("Test of Docs failed: rclone: 2026"));
    assert_eq!(logged.count(), 1);
    // With nothing said, nothing is added.
    std::fs::write(&waits, "").unwrap();
    let failure = ended().await.unwrap_err();
    assert_eq!((failure.code.as_str(), failure.params), ("test_timeout", Value::Null));
    core.stop.cancel();
}

/// restic tries a server that does not answer again and again: the test of a repository says
/// why it is not reached and where, without waiting for it, and all those of a plan at the
/// same time. A server that is there is waited for, however slow restic is.
#[tokio::test]
async fn a_repository_out_of_reach_says_why_without_waiting_for_restic() {
    let dir = tempfile::tempdir().unwrap();
    let core = start(dir.path(), None, true).await;
    let socket = &core.socket;
    let slow = |seconds: &str| std::fs::write(dir.path().join("cat-slow"), seconds).unwrap();
    slow("40");
    let data = dir.path().join("data").to_string_lossy().into_owned();
    std::fs::create_dir_all(&data).unwrap();
    // A port that refuses, until it is listened on below.
    let port = tokio::net::TcpSocket::new_v4().unwrap();
    port.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let address = port.local_addr().unwrap().to_string();
    let far = json!({"name": "Far", "kind": "rclone", "rclone_type": "sftp",
        "options": {"host": "noanswer.lan", "port": "2222", "user": "u"}});
    let rest = json!({"name": "Rest", "kind": "rest", "location": format!("http://{address}/")});
    let mut ids = Vec::new();
    for document in [far, rest] {
        let (status, _, body) = call(socket, "POST", "/api/v1/storages", &[], &document.to_string()).await;
        assert_eq!(status, 201, "{}", String::from_utf8_lossy(&body));
        ids.push(parsed(&body)["storage"]["id"].as_str().unwrap().to_string());
    }
    let document = json!({"name": "Docs", "storage": ids[0], "path": "docs", "paths": [data],
        "replicas": [{"storage": ids[1], "path": "docs"}]});
    let started = std::time::Instant::now();
    let (status, _, body) = call(socket, "POST", "/api/v1/plans", &[], &document.to_string()).await;
    let took = started.elapsed();
    let body = parsed(&body);
    assert_eq!(status, 201, "{body}");
    assert!(took < Duration::from_secs(20), "{took:?}: {body}");
    let plan = body["plan"]["id"].as_str().unwrap().to_string();
    let copy = body["plan"]["replicas"][0]["id"].as_str().unwrap().to_string();
    let said = |tested: &Value| (tested["state"].clone(), tested["code"].clone(), tested["params"].clone());
    let failed = |code: &str, address: &str| (json!("failed"), json!(code), json!({"address": address}));
    let expected = [
        (&plan, failed("storage_no_answer", "noanswer.lan:2222")),
        (&copy, failed("storage_refused", &address)),
    ];
    // In the configuration too, where the page reads it.
    let (_, _, config) = call(socket, "GET", "/api/v1/config", &[], "").await;
    let config = parsed(&config);
    for (repo, expected) in expected {
        assert_eq!(said(&body["tested"][repo]), expected, "{body}");
        let kept = config["repos"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["id"] == **repo)
            .unwrap();
        assert_eq!(said(&kept["tested"]), expected, "{kept}");
    }
    // The server is there now, and restic takes longer than the wait before it is asked: the
    // repository is created. A remote that fails for another reason leaves restic the word.
    let _listener = port.listen(8).unwrap();
    let document = json!({"name": "Far", "kind": "rclone", "rclone_type": "sftp",
        "options": {"host": "badhost.lan", "port": "2222", "user": "u"}});
    slow("6");
    let changed = format!("/api/v1/storages/{}", ids[0]);
    let (status, _, _) = call(socket, "PUT", &changed, &[], &document.to_string()).await;
    assert_eq!(status, 200);
    let (create, look) = (format!("/api/v1/repos/{copy}/test"), format!("/api/v1/repos/{plan}/test"));
    let (created, looked) = tokio::join!(
        call(socket, "POST", &create, &[], "{\"create\": true}"),
        call(socket, "POST", &look, &[], "")
    );
    assert_eq!(parsed(&created.2)["state"], "ok", "{}", parsed(&created.2));
    assert_eq!(parsed(&looked.2)["code"], "repo_missing", "{}", parsed(&looked.2));
    core.stop.cancel();
}

/// A backup that failed and waits for its next try is made again at once when its plan, or its storage, is
/// saved, with what they are now: that is how one puts right what was wrong. Not that of a paused plan.
#[tokio::test]
async fn what_is_put_right_is_tried_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let core = start(dir.path(), None, false).await;
    let (socket, engine) = (&core.socket, &core.parts.engine);
    let disk = crate::store::tests::local_storage(&core.parts.store, dir.path(), "disk").await;
    let data = dir.path().join("data");
    std::fs::write(data.join("a.txt"), "one").unwrap();
    let ask = async |method: &str, path: String, body: Value| {
        let (status, _, body) = call(socket, method, &path, &[], &body.to_string()).await;
        assert!(status < 300, "{method} {path}: {}", String::from_utf8_lossy(&body));
        parsed(&body)
    };
    let document = json!({"name": "Docs", "storage": disk, "path": "docs", "paths": [data]});
    let made = ask("POST", "/api/v1/plans".into(), document).await["plan"].clone();
    let plan = made["id"].as_str().unwrap().to_string();
    idle(&core).await;
    let says = dir.path().join("says-backup");
    let waiting = async || {
        std::fs::write(&says, "Fatal: dial tcp 192.0.2.1:22: connect: connection refused").unwrap();
        let op = engine
            .submit(crate::engine::BACKUP, &plan, Some(&plan), "schedule", Value::Null)
            .await;
        let op = op.ok().unwrap();
        while !op.public()["progress"]["retry_at"].is_number() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        std::fs::remove_file(&says).unwrap();
        op
    };
    let storage = json!({"name": "Disk", "kind": "local", "location": dir.path().join("repos/disk")});
    for (path, body) in [
        (format!("/api/v1/storages/{disk}"), storage),
        (format!("/api/v1/plans/{plan}"), {
            let mut now = made.clone();
            now["tags"] = json!(["put-right"]);
            now
        }),
    ] {
        let op = waiting().await;
        ask("PUT", path.clone(), body).await;
        assert_eq!(op.status(), "cancelled", "{path}");
        idle(&core).await;
        let last = core.parts.history.last(BACKUP, Some(&plan), None, DONE).unwrap().unwrap();
        assert!(last.id > op.id && last.row.status == SUCCESS, "{path}: {last:?}");
    }
    let op = waiting().await;
    let mut paused = core.parts.store.config().plan(&plan).map(|plan| json!(plan)).unwrap();
    paused["enabled"] = json!(false);
    ask("PUT", format!("/api/v1/plans/{plan}"), paused).await;
    assert_eq!((op.status(), engine.active_count()), ("queued".to_string(), 1));
    engine.cancel(op.id).await;
}

/// What runs for a plan ends with it: a first backup would go on for days for a plan that is no more. A
/// restore, which somebody waits for, does not.
#[tokio::test]
async fn a_plan_that_is_deleted_ends_what_runs_for_it() {
    let dir = tempfile::tempdir().unwrap();
    let core = start(dir.path(), None, false).await;
    let (socket, engine) = (&core.socket, &core.parts.engine);
    let disk = crate::store::tests::local_storage(&core.parts.store, dir.path(), "disk").await;
    let data = dir.path().join("data");
    std::fs::write(data.join("a.txt"), "one").unwrap();
    let post = async |path: String, body: Value| {
        let (_, _, body) = call(socket, "POST", &path, &[], &body.to_string()).await;
        parsed(&body)
    };
    let mut ids = Vec::new();
    for name in ["goes", "stays"] {
        let made = post(
            "/api/v1/plans".into(),
            json!({"name": name, "storage": disk, "path": name, "paths": [data]}),
        )
        .await;
        ids.push(made["plan"]["id"].as_str().unwrap().to_string());
    }
    let [goes, stays] = ids.try_into().unwrap();
    idle(&core).await;
    post(format!("/api/v1/plans/{goes}/run"), Value::Null).await;
    idle(&core).await;
    let held = (
        engine.repo_lock(&goes).write_owned().await,
        engine.repo_lock(&stays).write_owned().await,
    );
    let root = dir.path().join("restore").to_string_lossy().into_owned();
    let back = json!({"snapshot": "latest", "paths": [data], "root": root, "name": "back"});
    let mut queued = Vec::new();
    for (path, body) in [
        (format!("/api/v1/plans/{goes}/run"), Value::Null),
        (format!("/api/v1/repos/{goes}/check"), Value::Null),
        (format!("/api/v1/repos/{goes}/restore"), back),
        (format!("/api/v1/plans/{stays}/run"), Value::Null),
    ] {
        let op = post(path, body).await;
        queued.push(engine.active(op["id"].as_i64().unwrap()).unwrap());
    }
    assert_eq!(call(socket, "DELETE", &format!("/api/v1/plans/{goes}"), &[], "").await.0, 200);
    let now = || queued.iter().map(|op| op.status()).collect::<Vec<_>>();
    assert_eq!(now()[..2], ["cancelled", "cancelled"]);
    assert!(
        queued[0].with_log()["log"]
            .to_string()
            .contains("Stopped: the plan was deleted")
    );
    drop(held);
    idle(&core).await;
    assert_eq!(now()[2..], [SUCCESS, SUCCESS], "{}", queued[2].with_log());
    assert!(dir.path().join("restore/back").is_dir());
}

/// A backup under way goes where its plan does: one that writes to the storage of before, or to a copy that was
/// taken away, ends, and begins again. A copy taken away before its turn is not one that failed.
#[tokio::test]
async fn a_backup_follows_its_plan() {
    let dir = tempfile::tempdir().unwrap();
    let core = start(dir.path(), None, false).await;
    let (socket, store, engine) = (&core.socket, &core.parts.store, &core.parts.engine);
    let disk = crate::store::tests::local_storage(store, dir.path(), "disk").await;
    let far = crate::store::tests::local_storage(store, dir.path(), "far").await;
    let docs = dir.path().join("data/docs");
    std::fs::create_dir_all(&docs).unwrap();
    std::fs::write(docs.join("a.txt"), "one").unwrap();
    let ask = async |method: &str, path: String, body: &Value| {
        let (status, _, body) = call(socket, method, &path, &[], &body.to_string()).await;
        assert!(status < 300, "{path}: {status} {}", parsed(&body));
        parsed(&body)
    };
    let mut document = json!({"name": "Docs", "storage": disk, "path": "docs", "paths": [docs], "replicas": [{"storage": far, "path": "copy"}]});
    let made = ask("POST", "/api/v1/plans".into(), &document).await["plan"].clone();
    let plan = made["id"].as_str().unwrap().to_string();
    document["replicas"] = made["replicas"].clone();
    idle(&core).await;
    // Under way, with the command of restic that waits, in the phase it is named by.
    let begun = async |command: &str, phase: &str| {
        let waits = dir.path().join(format!("{command}-waits"));
        std::fs::write(&waits, "").unwrap();
        let op = ask("POST", format!("/api/v1/plans/{plan}/run"), &Value::Null).await["id"]
            .as_i64()
            .unwrap();
        while engine.active(op).unwrap().public()["progress"]["phase"] != phase {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        (engine.active(op).unwrap(), waits)
    };
    // What is made in its place, once it is changed: how that one ended.
    let changed = async |path: String, body: &Value, (op, waits): (Arc<crate::engine::Operation>, PathBuf)| {
        ask("PUT", path, body).await;
        assert_eq!(op.status(), "cancelled", "{}", op.with_log());
        let log = op.with_log()["log"].to_string();
        assert!(log.contains("Stopped: the plan does not back up there any more"), "{log}");
        std::fs::remove_file(waits).unwrap();
        idle(&core).await;
        let last = core
            .parts
            .history
            .last("backup", Some(&plan), None, crate::history::DONE)
            .unwrap()
            .unwrap();
        assert_eq!(
            (last.id > op.id, last.row.status.as_str(), last.row.trigger.as_str()),
            (true, SUCCESS, "manual"),
            "{:?} {:?}",
            last.row.error,
            last.row.error_code
        );
        last.row.summary.unwrap()
    };
    let put = format!("/api/v1/plans/{plan}");
    let at = |place: &str| dir.path().join("repos").join(place).join("data");
    let (op, waits) = begun("backup", "backup").await;
    document["path"] = json!("elsewhere");
    changed(put.clone(), &document, (op, waits)).await;
    assert!(!at("disk/docs").exists() && at("disk/elsewhere").exists());
    // The storage itself is somewhere else, with what is in it.
    let begun_there = begun("backup", "backup").await;
    let other = dir.path().join("repos/other");
    std::fs::rename(dir.path().join("repos/disk"), &other).unwrap();
    let mut storage = ask("GET", "/api/v1/config".into(), &Value::Null).await["storages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|one| one["id"] == disk)
        .unwrap()
        .clone();
    storage["location"] = json!(other);
    changed(format!("/api/v1/storages/{disk}"), &storage, begun_there).await;
    assert!(at("other/elsewhere").exists());
    // The copy that it is making is taken away; and then one that it was to make.
    let copying = begun("copy", "replicas").await;
    document["replicas"] = json!([]);
    let summary = changed(put.clone(), &document, copying).await;
    assert_eq!(summary.get("replicas"), None);
    // What the plan has when their turn comes is what counts for the other ones: one taken away while the
    // first is made, and one added while the files are read.
    let copies = |names: &[&str]| {
        names
            .iter()
            .map(|name| json!({"storage": far, "path": name}))
            .collect::<Value>()
    };
    let ended = async |(op, waits): (Arc<crate::engine::Operation>, PathBuf)| {
        std::fs::remove_file(waits).unwrap();
        idle(&core).await;
        let told = op.with_log();
        assert_eq!(
            (op.status().as_str(), told["log"].to_string().contains("Replica")),
            (SUCCESS, false),
            "{told}"
        );
    };
    document["replicas"] = copies(&["one", "two"]);
    let kept = ask("PUT", put.clone(), &document).await["plan"]["replicas"].clone();
    idle(&core).await;
    let copying = begun("copy", "replicas").await;
    document["replicas"] = json!([kept[0]]);
    ask("PUT", put.clone(), &document).await;
    ended(copying).await;
    assert!(at("far/one").exists() && !at("far/two").exists());
    let reading = begun("backup", "backup").await;
    document["replicas"] = json!([kept[0], {"storage": far, "path": "three"}]);
    ask("PUT", put.clone(), &document).await;
    ended(reading).await;
    assert!(at("far/three").exists());
    // It is at its copies, and the plan moves: nothing more is done where it was.
    let copying = begun("copy", "replicas").await;
    document["path"] = json!("again");
    changed(put.clone(), &document, copying).await;
    assert!(at("other/again").exists());
    // One that is paused as it moves only ends.
    let (op, waits) = begun("backup", "backup").await;
    document["path"] = json!("docs");
    document["enabled"] = json!(false);
    ask("PUT", put, &document).await;
    let backups = engine.status("").iter().filter(|op| op["kind"] == "backup").count();
    assert_eq!((op.status().as_str(), backups), ("cancelled", 0));
    std::fs::remove_file(waits).unwrap();
}

/// A backup asked before a restore from a copy goes to the plan's own repository: with that one lost, as when
/// one restores from a copy, the answer says so at once, and nothing is queued. Not when there is nothing to
/// back up.
#[tokio::test]
async fn a_backup_asked_before_a_restore_from_a_copy() {
    let dir = tempfile::tempdir().unwrap();
    let core = start(dir.path(), None, false).await;
    let (socket, store) = (&core.socket, &core.parts.store);
    let disk = crate::store::tests::local_storage(store, dir.path(), "disk").await;
    let far = crate::store::tests::local_storage(store, dir.path(), "far").await;
    let docs = dir.path().join("data/docs");
    std::fs::create_dir_all(&docs).unwrap();
    std::fs::write(docs.join("a.txt"), "one").unwrap();
    let document = json!({"name": "Docs", "storage": disk, "path": "docs", "paths": [docs], "replicas": [{"storage": far, "path": "copy"}]});
    let (_, _, made) = call(socket, "POST", "/api/v1/plans", &[], &document.to_string()).await;
    let made = parsed(&made)["plan"].clone();
    let (plan, copy) = (made["id"].as_str().unwrap(), made["replicas"][0]["id"].as_str().unwrap());
    idle(&core).await;
    assert_eq!(
        call(socket, "POST", &format!("/api/v1/plans/{plan}/run"), &[], "").await.0,
        202
    );
    idle(&core).await;
    let (_, _, listed) = call(socket, "GET", &format!("/api/v1/repos/{copy}/snapshots"), &[], "").await;
    let snapshot = parsed(&listed)[0]["id"].clone();
    let restore = async |first: bool| {
        let body =
            json!({"snapshot": snapshot, "paths": [docs], "into": "in_place", "existing": "replace", "backup_first": first});
        let path = format!("/api/v1/repos/{copy}/restore");
        let (status, _, body) = call(socket, "POST", &path, &[(HEADER_REAUTH, "1")], &body.to_string()).await;
        let queued = core.parts.engine.active_count();
        idle(&core).await;
        (status, parsed(&body), queued)
    };
    assert_eq!(restore(true).await.0, 202);
    std::fs::rename(dir.path().join("repos/disk/docs"), dir.path().join("gone")).unwrap();
    let (status, told, queued) = restore(true).await;
    assert_eq!((status, &told["error"], queued), (409, &json!("restore_no_backup_first"), 0));
    assert_eq!(told["problems"][0]["code"], "repo_missing", "{told}");
    assert_eq!(told["problems"][0]["field"], store.config().repo(plan).unwrap().name);
    assert_eq!(restore(false).await.0, 202);
    std::fs::remove_dir_all(&docs).unwrap();
    assert_eq!(restore(true).await.0, 202);
    assert_eq!(std::fs::read_to_string(docs.join("a.txt")).unwrap(), "one");
}

/// The storage of a plan is lost: a copy takes the place of its repository, once it is seen that it has
/// something. What was seen of the copy is said of the plan from then on; the repository of before stays as
/// a copy, which each backup fills again, or is left out of the plan.
#[tokio::test]
async fn a_copy_takes_the_place_of_a_lost_repository() {
    let dir = tempfile::tempdir().unwrap();
    let core = start(dir.path(), None, false).await;
    let (socket, store) = (&core.socket, &core.parts.store);
    let (disk, far) = (
        crate::store::tests::local_storage(store, dir.path(), "disk").await,
        crate::store::tests::local_storage(store, dir.path(), "far").await,
    );
    let data = dir.path().join("data");
    std::fs::write(data.join("a.txt"), "one").unwrap();
    let post = async |path: String, body: Value| {
        let (status, _, body) = call(socket, "POST", &path, &[], &body.to_string()).await;
        (status, parsed(&body))
    };
    let document = json!({"name": "Docs", "storage": disk, "path": "docs", "paths": [data], "replicas": [{"storage": far, "path": "copy"}]});
    let (status, made) = post("/api/v1/plans".into(), document).await;
    assert_eq!(status, 201, "{made}");
    let (plan, copy) = (
        made["plan"]["id"].as_str().unwrap().to_string(),
        made["plan"]["replicas"][0]["id"].as_str().unwrap().to_string(),
    );
    idle(&core).await;
    let take = |repo: &str| format!("/api/v1/repos/{repo}/use");
    let refused = async |repo: &str, body: Value, expected: (u16, &str)| {
        let (status, told) = post(take(repo), body).await;
        assert_eq!((status, told["error"].as_str().unwrap()), expected, "{told}");
        assert_eq!(
            store.config().plan(&plan).unwrap().places()[0],
            (plan.as_str(), disk.as_str(), "docs", false)
        );
    };
    refused("nope0000", json!({}), (404, "not_found")).await;
    refused(&plan, json!({}), (409, "repo_is_main")).await;
    refused(&copy, json!({"keep": "yes"}), (400, "invalid_document")).await;
    refused(&copy, json!({}), (409, "copy_empty")).await;
    // What another plan has in it says nothing of this one.
    let target = store.target(store.config().repo(&copy).unwrap(), None).unwrap();
    let stop = CancellationToken::new();
    let restic = async |arguments: &[&str]| {
        let arguments: Vec<String> = arguments.iter().map(ToString::to_string).collect();
        let done = core.parts.restic.run(&target, &arguments, None, None, None, false, &stop);
        assert_eq!(done.await.unwrap().exit_code, EXIT_OK, "{arguments:?}");
    };
    restic(&["backup", "--tag=qr-plan-another0", "--", &data.to_string_lossy()]).await;
    refused(&copy, json!({}), (409, "copy_empty")).await;
    let made = core.parts.restic.json(&target, &["snapshots"], &stop).await.unwrap();
    restic(&["forget", "--", made[0]["id"].as_str().unwrap()]).await;
    let run = async |path: String| {
        let (status, op) = post(path, Value::Null).await;
        assert_eq!(status, 202, "{op}");
        idle(&core).await;
        core.parts.history.get(op["id"].as_i64().unwrap()).unwrap().unwrap().row
    };
    assert_eq!(run(format!("/api/v1/plans/{plan}/run")).await.status, SUCCESS);
    // What is seen of the copy: it is damaged. And of the repository: a restore of it was tested.
    let tested = run(format!("/api/v1/repos/{plan}/verify")).await;
    assert_eq!(tested.status, SUCCESS);
    std::fs::write(dir.path().join("says-check"), "Fatal: repository contains errors").unwrap();
    assert_eq!(
        run(format!("/api/v1/repos/{copy}/check")).await.error_code.as_deref(),
        Some("repo_damaged")
    );
    std::fs::remove_file(dir.path().join("says-check")).unwrap();
    let doubts = |repo: &str| {
        let found = dashboard::doubts(&store.config(), &core.parts.history, &plan).unwrap();
        found.iter().filter(|look| look.row.repo.as_deref() == Some(repo)).count()
    };
    let verified = |repo: &str| core.parts.history.get_meta(&format!("verified:{repo}")).unwrap().is_some();
    assert_eq!(
        (doubts(&plan), doubts(&copy), verified(&plan), verified(&copy)),
        (0, 1, true, false)
    );
    // A snapshot of the repository that waits to be deleted is still of that one.
    core.parts
        .engine
        .deletions
        .ask(&plan, &["aaaaaaaa1111".into()], "ann", 0, 1)
        .await
        .unwrap();
    let keys = store.vault().recovery_key(&plan).to_string();
    assert!(!keys.is_empty() && keys != store.vault().recovery_key(&copy));

    let list = async |repo: &str| {
        parsed(
            &call(socket, "GET", &format!("/api/v1/repos/{repo}/snapshots"), &[], "")
                .await
                .2,
        )
    };
    let count = |list: Value| list.as_array().unwrap().len();
    assert_eq!((count(list(&plan).await), count(list(&copy).await)), (1, 1));

    // The disk dies. The copy itself not there, or an operation of the plan that runs: nothing changes.
    let at = |path: &str| dir.path().join("repos").join(path);
    std::fs::rename(at("far/copy"), at("far/away")).unwrap();
    refused(&copy, json!({}), (409, "repo_missing")).await;
    std::fs::rename(at("far/away"), at("far/copy")).unwrap();
    std::fs::rename(at("disk/docs"), at("disk/lost")).unwrap();
    let gate = core.parts.engine.repo_lock(&plan).write_owned().await;
    let (_, waits) = post(format!("/api/v1/repos/{plan}/stats"), Value::Null).await;
    refused(&copy, json!({}), (409, "plan_busy")).await;
    drop(gate);
    core.parts.engine.cancel(waits["id"].as_i64().unwrap()).await;

    // The backup that found it lost, and waits for its next try, is no reason to wait.
    let says = dir.path().join("says-backup");
    std::fs::write(&says, "Fatal: dial tcp 192.0.2.1:22: connect: connection refused").unwrap();
    let (_, night) = post(format!("/api/v1/plans/{plan}/run"), Value::Null).await;
    let night = core.parts.engine.active(night["id"].as_i64().unwrap()).unwrap();
    while !night.public()["progress"]["retry_at"].is_number() {
        assert!(night.public()["ended"].is_null(), "{}", night.with_log());
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let (status, told) = post(take(&copy), Value::Null).await;
    assert_eq!(status, 200, "{told}");
    assert_eq!(night.status(), "cancelled");
    std::fs::remove_file(&says).unwrap();
    let places = |config: &crate::config::Config| {
        let places = config.plan(&plan).unwrap().places().into_iter();
        places
            .map(|(id, storage, path, _)| (id.to_string(), storage.to_string(), path.to_string()))
            .collect::<Vec<_>>()
    };
    let place = |id: &String, storage: &String, path: &str| (id.clone(), storage.clone(), path.to_string());
    assert_eq!(
        places(&store.config()),
        [place(&plan, &far, "copy"), place(&copy, &disk, "docs")]
    );
    assert_eq!(told["plan"]["storage"], json!(far));
    assert_eq!(
        (&told["tested"][&plan]["state"], &told["tested"][&copy]["code"]),
        (&json!("ok"), &json!("repo_missing"))
    );
    assert_eq!(
        (doubts(&plan), doubts(&copy), verified(&plan), verified(&copy)),
        (1, 0, false, true)
    );
    let waiting = core.parts.engine.deletions.list();
    assert_eq!((waiting.len(), &waiting[0].repo), (1, &copy));
    assert_eq!(store.vault().recovery_key(&copy), keys);
    let audit = core.parts.logs.since(0).into_iter().map(|line| line.text).collect::<Vec<_>>();
    assert!(
        audit.iter().any(
            |line| line.contains("The repository of Docs is now what was its copy") && line.ends_with("stays as its copy")
        ),
        "{audit:?}"
    );
    // The plan's snapshots are those of the copy, at once, and not the ones read before of the other, which is
    // lost; its next backup goes there.
    assert_eq!(list(&plan).await.as_array().unwrap().len(), 1);
    assert_eq!(list(&copy).await["error"], "repo_missing");
    // A new disk in the place of the old one: made again there, it has all of it after the next backup.
    let (status, again) = post(format!("/api/v1/repos/{copy}/test"), json!({"create": true})).await;
    assert_eq!((status, &again["state"]), (200, &json!("ok")));
    idle(&core).await;
    let next = run(format!("/api/v1/plans/{plan}/run")).await;
    assert_eq!(next.status, SUCCESS, "{next:?}");
    assert_eq!(next.summary.unwrap()["replicas"][0], json!({"repo": copy, "ok": true}));
    let times = |list: Value| {
        list.as_array()
            .unwrap()
            .iter()
            .map(|snap| snap["time"].clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(times(list(&plan).await), times(list(&copy).await));
    assert_eq!(list(&copy).await.as_array().unwrap().len(), 2);

    // And back, the one of before left out of the plan: what is in it stays.
    let (status, told) = post(take(&copy), json!({"keep": false})).await;
    assert_eq!(
        (status, places(&store.config())),
        (200, vec![place(&plan, &disk, "docs")]),
        "{told}"
    );
    assert_eq!(told["tested"].as_object().unwrap().len(), 1);
    assert!(at("far/copy").is_dir());
    core.stop.cancel();
}

/// A repository locked by a run that did not end, or by another machine: whoever asks the page
/// for something in it is told so, rather than left waiting as an operation does. The lock
/// stays, however old: it goes with the next operation, or with Unlock.
#[tokio::test]
async fn a_locked_repository_is_told_to_who_asks() {
    let dir = tempfile::tempdir().unwrap();
    let core = start(dir.path(), None, true).await;
    let socket = &core.socket;
    let (data, location) = (dir.path().join("data"), dir.path().join("repos/disk"));
    std::fs::create_dir_all(&data).unwrap();
    std::fs::create_dir_all(&location).unwrap();
    std::fs::write(data.join("a.txt"), "one").unwrap();
    let document = json!({"name": "Disk", "kind": "local", "location": location}).to_string();
    let (_, _, body) = call(socket, "POST", "/api/v1/storages", &[], &document).await;
    let storage = parsed(&body)["storage"]["id"].clone();
    let document = json!({"name": "Docs", "storage": storage, "path": "docs", "paths": [data]}).to_string();
    let (status, _, body) = call(socket, "POST", "/api/v1/plans", &[], &document).await;
    assert_eq!(status, 201, "{}", parsed(&body));
    let id = parsed(&body)["plan"]["id"].as_str().unwrap().to_string();
    let run = format!("/api/v1/plans/{id}/run");
    for _ in 0..2 {
        assert_eq!(call(socket, "POST", &run, &[], "").await.0, 202);
        idle(&core).await;
    }
    let (_, _, body) = call(socket, "GET", &format!("/api/v1/repos/{id}/snapshots"), &[], "").await;
    let ids: Vec<String> = (0..2).map(|n| parsed(&body)[n]["id"].as_str().unwrap().to_string()).collect();
    let left = leave_lock(&location.join("docs"), 'a', 45);
    let back = json!({"snapshot": "latest", "paths": [data], "into": "in_place", "existing": "rollback"}).to_string();
    for (method, path, body) in [
        ("GET", "snapshots?refresh=1".to_string(), ""),
        ("GET", "find?pattern=a.txt".to_string(), ""),
        ("GET", "ls?snapshot=latest&path=/".to_string(), ""),
        ("GET", format!("diff?from={}&to={}", ids[1], ids[0]), ""),
        ("GET", format!("download?snapshot=latest&path={}/a.txt", data.display()), ""),
        ("POST", "restore/preview".to_string(), back.as_str()),
    ] {
        let (status, _, body) = call(socket, method, &format!("/api/v1/repos/{id}/{path}"), &[], body).await;
        assert_eq!(
            (status, parsed(&body)["error"].clone()),
            (502, json!("repo_locked")),
            "{path}"
        );
    }
    let (_, _, body) = call(socket, "POST", &format!("/api/v1/repos/{id}/test"), &[], "").await;
    assert_eq!(parsed(&body)["code"], "repo_locked", "{}", parsed(&body));
    assert!(left.exists());
    // Not when it is an operation of here that has it alone, a check that goes on for hours.
    let waits = dir.path().join("check-waits");
    std::fs::write(&waits, "").unwrap();
    let (_, _, body) = call(socket, "POST", &format!("/api/v1/repos/{id}/check"), &[], "").await;
    let check = core.parts.engine.active(parsed(&body)["id"].as_i64().unwrap()).unwrap();
    while check.status() != "running" {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let (_, _, body) = call(socket, "POST", &format!("/api/v1/repos/{id}/test"), &[], "").await;
    assert_eq!(parsed(&body)["state"], "ok", "{}", parsed(&body));
    assert!(core.parts.engine.cancel(check.id).await);
    std::fs::remove_file(&waits).unwrap();
    // Once unlocked, all is as before.
    assert_eq!(
        call(socket, "POST", &format!("/api/v1/repos/{id}/unlock"), &[], "").await.0,
        202
    );
    idle(&core).await;
    let (status, _, _) = call(socket, "GET", &format!("/api/v1/repos/{id}/snapshots?refresh=1"), &[], "").await;
    assert_eq!((status, left.exists()), (200, false));
    // Held by a run that ends in time: the file, and in it nothing of restic's wait.
    let held = leave_lock_until(&location.join("docs"), "dump");
    let file = format!("/api/v1/repos/{id}/download?snapshot=latest&path={}/a.txt", data.display());
    let (status, _, body) = call(socket, "GET", &file, &[], "").await;
    assert_eq!((status, String::from_utf8(body).unwrap().as_str()), (200, "one"));
    assert!(!held.exists());
    core.stop.cancel();
}

/// A check that goes on for hours keeps nobody from looking into the backups, nor from taking files out of them:
/// what only reads goes on beside it, without the lock that restic would not give.
#[tokio::test]
async fn a_check_keeps_nobody_from_reading() {
    let dir = tempfile::tempdir().unwrap();
    let core = start(dir.path(), None, true).await;
    let socket = &core.socket;
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join("a.txt"), "one").unwrap();
    let disk = crate::store::tests::local_storage(&core.parts.store, dir.path(), "disk").await;
    let document = json!({"name": "Docs", "storage": disk, "path": "docs", "paths": [data]}).to_string();
    let (status, _, body) = call(socket, "POST", "/api/v1/plans", &[], &document).await;
    assert_eq!(status, 201, "{}", parsed(&body));
    let id = parsed(&body)["plan"]["id"].as_str().unwrap().to_string();
    for _ in 0..2 {
        idle(&core).await;
        let run = format!("/api/v1/plans/{id}/run");
        assert_eq!(call(socket, "POST", &run, &[], "").await.0, 202);
    }
    idle(&core).await;
    let (_, _, body) = call(socket, "GET", &format!("/api/v1/repos/{id}/snapshots"), &[], "").await;
    let ids: Vec<String> = (0..2).map(|n| parsed(&body)[n]["id"].as_str().unwrap().to_string()).collect();
    let back = json!({"snapshot": "latest", "paths": [data], "into": "in_place", "existing": "rollback"}).to_string();
    let reads = [
        ("GET", "snapshots?refresh=1".to_string(), ""),
        ("GET", "find?pattern=a.txt".to_string(), ""),
        ("GET", "ls?snapshot=latest&path=/".to_string(), ""),
        ("GET", format!("diff?from={}&to={}", ids[1], ids[0]), ""),
        ("GET", format!("download?snapshot=latest&path={}/a.txt", data.display()), ""),
        ("POST", "restore/preview".to_string(), back.as_str()),
    ];
    let waits = dir.path().join("check-waits");
    std::fs::write(&waits, "").unwrap();
    let (_, _, body) = call(socket, "POST", &format!("/api/v1/repos/{id}/check"), &[], "").await;
    let check = core.parts.engine.active(parsed(&body)["id"].as_i64().unwrap()).unwrap();
    // The made-up restic locks the repository meanwhile, as restic does.
    let locks = dir.path().join("repos/disk/docs/locks");
    while std::fs::read_dir(&locks).map_or(0, Iterator::count) == 0 {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    for over in [false, true] {
        for (method, path, body) in &reads {
            let (status, _, body) = call(socket, method, &format!("/api/v1/repos/{id}/{path}"), &[], body).await;
            assert_eq!(status, 200, "{path}: {}", String::from_utf8_lossy(&body));
        }
        assert_eq!(check.status() == "running", !over);
        let _ = std::fs::remove_file(&waits);
        check.finished().await;
        assert_eq!(check.status(), "success");
    }
    core.stop.cancel();
}

/// Send a POST over the Unix socket and go away without its answer, once begun has ended.
async fn ask_and_leave(socket: &FsPath, uri: &str, headers: &[(&str, &str)], body: &str, begun: impl Future<Output = ()>) {
    use tokio::io::AsyncWriteExt;
    let mut stream = tokio::net::UnixStream::connect(socket).await.unwrap();
    let length = body.len().to_string();
    let lines: Vec<String> = [("host", "core"), ("content-length", length.as_str())]
        .iter()
        .chain(headers)
        .map(|(name, value)| format!("{name}: {value}\r\n"))
        .collect();
    let request = format!("POST {uri} HTTP/1.1\r\n{}\r\n{body}", lines.concat());
    stream.write_all(request.as_bytes()).await.unwrap();
    begun.await;
}

/// A check that waits for a long download to end keeps nobody from looking: it steps aside, as for the copy of
/// a backup, and is made once the download is over, or given up.
#[tokio::test]
async fn a_long_download_keeps_nobody_from_looking() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let dir = tempfile::tempdir().unwrap();
    let core = start(dir.path(), None, false).await;
    let socket = &core.socket;
    let disk = crate::store::tests::local_storage(&core.parts.store, dir.path(), "disk").await;
    let data = dir.path().join("data");
    std::fs::write(data.join("a.txt"), "one").unwrap();
    let document = json!({"name": "Docs", "storage": disk, "path": "docs", "paths": [data]}).to_string();
    let (_, _, body) = call(socket, "POST", "/api/v1/plans", &[], &document).await;
    let id = parsed(&body)["plan"]["id"].as_str().unwrap().to_string();
    idle(&core).await;
    call(socket, "POST", &format!("/api/v1/plans/{id}/run"), &[], "").await;
    idle(&core).await;
    std::fs::write(dir.path().join("dump-hangs"), "").unwrap();
    let mut download = tokio::net::UnixStream::connect(socket).await.unwrap();
    let path = format!("/api/v1/repos/{id}/download?snapshot=latest&path={}/a.txt", data.display());
    let request = format!("GET {path} HTTP/1.1\r\nhost: core\r\n\r\n");
    download.write_all(request.as_bytes()).await.unwrap();
    let mut begun = [0; 12];
    download.read_exact(&mut begun).await.unwrap();
    assert_eq!(&begun, b"HTTP/1.1 200");
    // What removes snapshots knows of it, and does not wait for its end (is_taken_from).
    let downloaded = || core.parts.engine.turns(&id).is_downloaded();
    assert!(downloaded());
    let (_, _, body) = call(socket, "POST", &format!("/api/v1/repos/{id}/check"), &[], "").await;
    let check = core.parts.engine.active(parsed(&body)["id"].as_i64().unwrap()).unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    let (status, _, body) = call(socket, "GET", &format!("/api/v1/repos/{id}/snapshots?refresh=1"), &[], "").await;
    assert_eq!((status, check.status().as_str()), (200, "queued"), "{}", parsed(&body));
    drop(download);
    idle(&core).await;
    assert_eq!(check.status(), SUCCESS, "{}", check.with_log());
    assert!(!downloaded());
}

/// A download that is left paused in the browser, which keeps its connection, ends after a while: restic is stopped
/// and the repository is free, for a prune that waits for it.
#[tokio::test]
async fn a_download_left_paused_ends() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let dir = tempfile::tempdir().unwrap();
    let core = start(dir.path(), None, false).await;
    let socket = &core.socket;
    let disk = crate::store::tests::local_storage(&core.parts.store, dir.path(), "disk").await;
    let data = dir.path().join("data");
    // More than what the connection holds by itself.
    let whole = 32 << 20;
    std::fs::File::create(data.join("film")).unwrap().set_len(whole).unwrap();
    let document = json!({"name": "Docs", "storage": disk, "path": "docs", "paths": [data]}).to_string();
    let (_, _, body) = call(socket, "POST", "/api/v1/plans", &[], &document).await;
    let id = parsed(&body)["plan"]["id"].as_str().unwrap().to_string();
    idle(&core).await;
    call(socket, "POST", &format!("/api/v1/plans/{id}/run"), &[], "").await;
    idle(&core).await;
    let mut download = tokio::net::UnixStream::connect(socket).await.unwrap();
    let path = format!("/api/v1/repos/{id}/download?snapshot=latest&path={}/film", data.display());
    let request = format!("GET {path} HTTP/1.1\r\nhost: core\r\nconnection: close\r\n\r\n");
    download.write_all(request.as_bytes()).await.unwrap();
    let mut begun = [0; 12];
    download.read_exact(&mut begun).await.unwrap();
    assert_eq!(&begun, b"HTTP/1.1 200");
    let downloaded = || core.parts.engine.turns(&id).is_downloaded();
    assert!(downloaded());
    for _ in 0..200 {
        if !downloaded() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(!downloaded(), "nobody took it");
    let said = |line: &crate::procs::LogLine| line.text.contains("stood still for an hour");
    assert!(core.parts.logs.since(0).iter().any(said));
    // Who goes on later does not take what there is for the whole.
    let mut rest = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(10), download.read_to_end(&mut rest)).await;
    assert!((rest.len() as u64) < whole && !rest.ends_with(b"0\r\n\r\n"), "{}", rest.len());
}

/// What is in a storage where nothing can be written any more is looked at, searched and downloaded: a download too that
/// is the first thing asked of it, which cannot be made again halfway. Its test says why it takes no backup.
#[tokio::test]
async fn what_is_in_a_full_or_read_only_storage_is_downloaded() {
    let dir = tempfile::tempdir().unwrap();
    let core = start(dir.path(), None, false).await;
    let socket = &core.socket;
    let disk = crate::store::tests::local_storage(&core.parts.store, dir.path(), "disk").await;
    let data = dir.path().join("data");
    std::fs::write(data.join("letter"), "Dear all").unwrap();
    let document = json!({"name": "Docs", "storage": disk, "path": "docs", "paths": [data], "retries": 0}).to_string();
    let (_, _, body) = call(socket, "POST", "/api/v1/plans", &[], &document).await;
    let id = parsed(&body)["plan"]["id"].as_str().unwrap().to_string();
    idle(&core).await;
    call(socket, "POST", &format!("/api/v1/plans/{id}/run"), &[], "").await;
    idle(&core).await;
    let refused = dir.path().join("repos/disk/docs/nothing-written");
    let letter = format!("download?snapshot=latest&path={}/letter", data.display());
    for (kind, code) in [("full", "storage_full"), ("read-only", "storage_read_only")] {
        // From one moment to the next, with somebody who was looking.
        let _ = std::fs::remove_file(&refused);
        call(socket, "POST", &format!("/api/v1/plans/{id}/run"), &[], "").await;
        idle(&core).await;
        std::fs::write(&refused, kind).unwrap();
        let (status, _, body) = call(socket, "GET", &format!("/api/v1/repos/{id}/{letter}"), &[], "").await;
        assert_eq!(
            (status, body.as_slice()),
            (200, &b"Dear all"[..]),
            "{kind}: {}",
            String::from_utf8_lossy(&body)
        );
        // The backup of the night fails.
        call(socket, "POST", &format!("/api/v1/plans/{id}/run"), &[], "").await;
        idle(&core).await;
        let (_, _, body) = call(socket, "GET", "/api/v1/operations?limit=1", &[], "").await;
        let last = parsed(&body);
        assert_eq!(last[0]["error_code"], code, "{last}");
        let (status, _, body) = call(socket, "GET", &format!("/api/v1/repos/{id}/{letter}"), &[], "").await;
        assert_eq!(
            (status, body.as_slice()),
            (200, &b"Dear all"[..]),
            "{}",
            String::from_utf8_lossy(&body)
        );
        for asked in [
            "snapshots?fresh=1".to_string(),
            format!("ls?snapshot=latest&path={}", data.display()),
            "find?pattern=letter".to_string(),
        ] {
            let (status, _, body) = call(socket, "GET", &format!("/api/v1/repos/{id}/{asked}"), &[], "").await;
            let said = String::from_utf8_lossy(&body);
            assert!(
                status == 200 && said.contains(if asked.starts_with('s') { "short_id" } else { "letter" }),
                "{asked}: {said}"
            );
        }
        let state = test_and_record(&core.parts, &id, false).await;
        assert_eq!((&state["state"], &state["code"]), (&json!("failed"), &json!(code)), "{state}");
    }
}

/// A change is finished, and has its line in the audit log, though who asked went away; what
/// only looks stops instead, and leaves its place to the next.
#[tokio::test]
async fn changes_do_not_need_who_asked() {
    let dir = tempfile::tempdir().unwrap();
    let core = start(dir.path(), None, false).await;
    let socket = &core.socket;
    let location = dir.path().join("repos/disk").to_string_lossy().into_owned();
    std::fs::create_dir_all(&location).unwrap();
    let document = json!({"name": "Disk", "kind": "local", "location": location}).to_string();
    let (_, _, body) = call(socket, "POST", "/api/v1/storages", &[], &document).await;
    let storage = parsed(&body)["storage"]["id"].as_str().unwrap().to_string();
    let data = dir.path().join("data").to_string_lossy().into_owned();
    let mut plans = Vec::new();
    for path in ["a", "b"] {
        let document = json!({"name": path, "storage": storage, "path": path, "paths": [data]}).to_string();
        let (status, _, body) = call(socket, "POST", "/api/v1/plans", &[], &document).await;
        assert_eq!(status, 201, "{}", String::from_utf8_lossy(&body));
        plans.push(parsed(&body)["plan"]["id"].as_str().unwrap().to_string());
    }
    idle(&core).await;
    // The global key of two repositories, with who asked gone at the first one.
    std::fs::write(dir.path().join("key-slow"), "0.6").unwrap();
    let headers = [(HEADER_REAUTH, "1"), (HEADER_USER, "anna"), (HEADER_CLIENT, "198.51.100.7")];
    let change = json!({"new": "second-global-1", "confirm": keys::CHANGE_PHRASE}).to_string();
    let started = Instant::now();
    ask_and_leave(socket, "/api/v1/key", &headers, &change, async {
        while core.parts.engine.active_count() == 0 && started.elapsed() < Duration::from_secs(20) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    assert_eq!(core.parts.engine.active_count(), 1, "still at the first repository");
    let line = "POST /api/v1/key by \"anna\" from \"198.51.100.7\": 200";
    let audited = || {
        core.parts
            .logs
            .since(0)
            .iter()
            .any(|l| l.source == SOURCE_AUDIT && l.text == line)
    };
    let started = Instant::now();
    while !audited() && started.elapsed() < Duration::from_secs(20) {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        audited(),
        "{:?}",
        core.parts.logs.since(0).iter().map(|l| l.text.clone()).collect::<Vec<_>>()
    );
    assert_eq!(core.parts.store.vault().global_password(), "second-global-1");
    for plan in &plans {
        let (_, _, body) = call(socket, "POST", &format!("/api/v1/repos/{plan}/test"), &[], "").await;
        assert_eq!(parsed(&body)["state"], "ok", "{}", String::from_utf8_lossy(&body));
    }
    // A change that takes longer than an answer may: it is said to go on, and it does.
    std::fs::write(dir.path().join("key-slow"), "11").unwrap();
    let own = format!("/api/v1/repos/{}/key", plans[0]);
    let (status, _, body) = call(socket, "POST", &own, &headers, "{}").await;
    assert_eq!((status, parsed(&body)), (202, json!({"running": true})));
    idle(&core).await;
    std::fs::remove_file(dir.path().join("key-slow")).unwrap();
    assert_eq!(
        core.parts.store.vault().repo_password(&plans[0]).len(),
        keys::GENERATED_LENGTH
    );
    let (_, _, body) = call(socket, "POST", &format!("/api/v1/repos/{}/test", plans[0]), &[], "").await;
    assert_eq!(parsed(&body)["state"], "ok");
    // A dry run left halfway: the next one has the place long before the time of the first is over.
    // Not at once: a program that another test starts just then holds the connection too, until it
    // is the program it is to be.
    std::fs::write(dir.path().join("scan-slow"), "").unwrap();
    let draft = json!({"paths": [data]}).to_string();
    let dry = "/api/v1/plans/dry-run";
    let turns = &core.parts.turns;
    ask_and_leave(socket, dry, &[], &draft, turns.dry_run.taken()).await;
    turns.shorten(Duration::from_secs(3));
    let started = Instant::now();
    let mut status = 409;
    while status == 409 && started.elapsed() < Duration::from_secs(20) {
        tokio::time::sleep(Duration::from_millis(20)).await;
        status = call(socket, "POST", dry, &[], &draft).await.0;
    }
    assert_eq!(status, 200);
}

#[tokio::test]
async fn keys_remotes_and_helpers() {
    let dir = tempfile::tempdir().unwrap();
    let core = start(dir.path(), None, true).await;
    let socket = &core.socket;
    let reauth = [(HEADER_REAUTH, "1")];
    let location = dir.path().join("repos/disk").to_string_lossy().into_owned();
    std::fs::create_dir_all(&location).unwrap();
    std::fs::create_dir_all(dir.path().join("data")).unwrap();
    let data = dir.path().join("data").to_string_lossy().into_owned();
    let document = json!({"name": "Disk", "kind": "local", "location": location}).to_string();
    let (_, _, body) = call(socket, "POST", "/api/v1/storages", &[], &document).await;
    let storage = parsed(&body)["storage"]["id"].as_str().unwrap().to_string();
    let document = json!({"name": "K", "storage": storage, "path": "k", "paths": [data]}).to_string();
    let (status, _, body) = call(socket, "POST", "/api/v1/plans", &[], &document).await;
    assert_eq!(status, 201, "{}", String::from_utf8_lossy(&body));
    let id = parsed(&body)["plan"]["id"].as_str().unwrap().to_string();
    // A generated repository key is shown once.
    let (status, _, body) = call(socket, "POST", &format!("/api/v1/repos/{id}/key"), &reauth, "{}").await;
    assert_eq!(status, 200);
    let key = parsed(&body)["key"].as_str().unwrap().to_string();
    let (_, _, body) = call(
        socket,
        "POST",
        "/api/v1/key/reveal",
        &reauth,
        &json!({"repo": id}).to_string(),
    )
    .await;
    assert_eq!(parsed(&body)["key"], key);
    assert_eq!(
        call(socket, "POST", "/api/v1/key/reveal", &reauth, "{\"repo\": \"zzzz9999\"}")
            .await
            .0,
        404
    );
    assert_eq!(
        call(
            socket,
            "POST",
            &format!("/api/v1/repos/{id}/key"),
            &reauth,
            "{\"use_global\": 1}"
        )
        .await
        .0,
        400
    );
    assert_eq!(
        call(socket, "POST", &format!("/api/v1/repos/{id}/key"), &reauth, "{\"new\": 1}")
            .await
            .0,
        400
    );
    assert_eq!(call(socket, "POST", "/api/v1/repos/zzzz9999/key", &reauth, "{}").await.0, 404);
    assert_eq!(
        call(
            socket,
            "POST",
            &format!("/api/v1/repos/{id}/key"),
            &reauth,
            "{\"new\": \"short\"}"
        )
        .await
        .0,
        400
    );
    // The global key: the repository has its own, so none moves.
    let generate = json!({"confirm": keys::CHANGE_PHRASE}).to_string();
    let (_, _, body) = call(socket, "POST", "/api/v1/key", &reauth, &generate).await;
    let body = parsed(&body);
    assert_eq!(body["repos"], json!([]));
    assert_eq!(body["key"].as_str().unwrap().len(), keys::GENERATED_LENGTH);
    assert_eq!(call(socket, "POST", "/api/v1/key", &reauth, "{\"new\": 5}").await.0, 400);
    // Once set, changing it needs the phrase typed.
    let (status, _, body) = call(socket, "POST", "/api/v1/key", &reauth, "{\"new\": \"a-given-key-12\"}").await;
    assert_eq!((status, parsed(&body)["error"].clone()), (400, json!("confirm_phrase")));
    let change = json!({"new": "a-given-key-12", "confirm": keys::CHANGE_PHRASE}).to_string();
    let (_, _, body) = call(socket, "POST", "/api/v1/key", &reauth, &change).await;
    assert!(parsed(&body).get("key").is_none());
    // Protected snapshots: not even with the password.
    let (status, _, body) = call(socket, "POST", &format!("/api/v1/repos/{id}/snapshots/forget"), &reauth, "{}").await;
    assert_eq!((status, parsed(&body)["error"].clone()), (403, json!("snapshots_protected")));
    // An rclone storage: tested through its remote, named by the storage id.
    let document =
        json!({"name": "Box", "kind": "rclone", "rclone_type": "sftp", "options": {"host": "example.com", "user": "u"}});
    let (status, _, body) = call(socket, "POST", "/api/v1/storages", &[], &document.to_string()).await;
    assert_eq!(status, 201, "{}", String::from_utf8_lossy(&body));
    let body = parsed(&body);
    let remote = body["storage"]["id"].as_str().unwrap().to_string();
    assert_eq!(body["tested"]["state"], "ok", "{body}");
    assert_eq!(
        parsed(
            &call(socket, "POST", &format!("/api/v1/storages/{remote}/test"), &[], "")
                .await
                .2
        )["state"],
        "ok"
    );
    let listing = parsed(
        &call(socket, "GET", &format!("/api/v1/storages/{remote}/folders"), &[], "")
            .await
            .2,
    );
    assert_eq!(
        (listing["folders"].clone(), listing["repo"].clone()),
        (json!([]), json!(false))
    );
    // Jottacloud: the login token is exchanged, never kept; a refused one saves nothing.
    let jotta = |token: &str| {
        json!({"name": "Jotta", "kind": "rclone", "rclone_type": "jottacloud", "options": {"hard_delete": "true"},
            "secrets": {"login_token": token}})
        .to_string()
    };
    let (status, _, body) = call(socket, "POST", "/api/v1/storages", &[], &jotta("bad-token")).await;
    let body = parsed(&body);
    assert_eq!((status, body["error"].clone()), (400, json!("login_failed")), "{body}");
    assert_eq!(body["problems"][0]["field"], "secrets.login_token");
    let (status, _, body) = call(socket, "POST", "/api/v1/storages", &[], &jotta("Zm9vYmFy")).await;
    assert_eq!(status, 201, "{}", String::from_utf8_lossy(&body));
    let body = parsed(&body);
    let jotta_id = body["storage"]["id"].as_str().unwrap().to_string();
    assert_eq!(body["storage"]["options"]["client_id"], "jottacli");
    let names = body["storage"]["secret_names"].clone();
    assert!(
        names.as_array().unwrap().contains(&json!("token")) && !names.to_string().contains("login"),
        "{names}"
    );
    let conf = std::fs::read_to_string(&core.parts.store.rclone.conf).unwrap();
    assert!(
        conf.contains("at-Zm9vYmFy") && conf.contains("configVersion = 1") && !conf.contains("login_token"),
        "{conf}"
    );
    assert_eq!(
        call(socket, "DELETE", &format!("/api/v1/storages/{jotta_id}"), &[], "")
            .await
            .0,
        200
    );
    let document =
        json!({"name": "Box", "kind": "rclone", "rclone_type": "sftp", "options": {"host": "bad.example.com", "user": "u"}});
    let (_, _, body) = call(
        socket,
        "PUT",
        &format!("/api/v1/storages/{remote}"),
        &[],
        &document.to_string(),
    )
    .await;
    assert_eq!(parsed(&body)["tested"]["state"], "failed");
    let (status, _, body) = call(socket, "GET", &format!("/api/v1/storages/{remote}/folders"), &[], "").await;
    assert_eq!((status, parsed(&body)["error"].clone()), (400, json!("rclone_failed")));
    assert_eq!(
        call(socket, "DELETE", &format!("/api/v1/storages/{remote}"), &[], "").await.0,
        200
    );
    assert_eq!(
        call(socket, "DELETE", &format!("/api/v1/storages/{remote}"), &[], "").await.0,
        404
    );
    // Settings, notifications, cron, browse, logs, config.
    assert_eq!(
        call(socket, "PUT", "/api/v1/settings", &[], "{\"max_concurrent\": 2}")
            .await
            .0,
        200
    );
    assert_eq!(
        call(socket, "PUT", "/api/v1/settings", &[], "{\"max_concurrent\": 0}")
            .await
            .0,
        400
    );
    assert_eq!(call(socket, "PUT", "/api/v1/settings", &[], "x").await.0, 400);
    let (status, _, body) = call(socket, "POST", "/api/v1/notify/test", &[], "").await;
    assert_eq!((status, parsed(&body)["error"].clone()), (502, json!("notify_unset")));
    // One that fails says why, here and in the log, and never the address, which holds the token.
    let settings = json!({"max_concurrent": 2, "notify_format": "json", "notify_url": "https://name.invalid/a-token"});
    let (status, ..) = call(socket, "PUT", "/api/v1/settings", &[], &settings.to_string()).await;
    assert_eq!(status, 200);
    let (status, _, body) = call(socket, "POST", "/api/v1/notify/test", &[], "").await;
    let refused = parsed(&body);
    assert_eq!((status, &refused["error"]), (502, &json!("notify_failed")));
    let why = refused["problems"][0]["params"]["text"].as_str().unwrap().to_string();
    assert!(why.starts_with("name.invalid: ") && !why.contains("a-token"), "{why}");
    let told = format!("Cannot send the test notification: {why}");
    assert!(core.parts.logs.since(0).iter().any(|line| line.text == told));
    let (status, ..) = call(
        socket,
        "PUT",
        "/api/v1/settings",
        &[],
        "{\"max_concurrent\": 2, \"notify_url\": \"\"}",
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(
        parsed(&call(socket, "GET", "/api/v1/cron?expr=0+3+*+*+*", &[], "").await.2)["runs"]
            .as_array()
            .unwrap()
            .len(),
        5
    );
    assert_eq!(call(socket, "GET", "/api/v1/cron?expr=x", &[], "").await.0, 400);
    assert_eq!(
        call(socket, "GET", &format!("/api/v1/browse?path={data}"), &[], "").await.0,
        200
    );
    assert_eq!(call(socket, "GET", "/api/v1/browse?path=/etc", &[], "").await.0, 400);
    assert!(
        !parsed(&call(socket, "GET", "/api/v1/logs?since=0", &[], "").await.2)
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(call(socket, "GET", "/api/v1/logs?since=x", &[], "").await.0, 400);
    let config = parsed(&call(socket, "GET", "/api/v1/config", &[], "").await.2);
    assert_eq!(config["protect"], true);
    assert_eq!(config["host"], "testhost");
    assert!(config["roots"]["backup"].is_array());
    // Of the folders that may be backed up, those that are not there.
    assert_eq!(config["roots"]["absent"], json!([]));
    std::fs::rename(&data, format!("{data}-away")).unwrap();
    let config = parsed(&call(socket, "GET", "/api/v1/config", &[], "").await.2);
    assert_eq!(config["roots"]["absent"], json!([data]));
    assert!(config["snapshots_possible"].is_boolean());
    assert!(config["snapshots_problem"].is_string());
    assert!(config["podman_problem"].is_string());
    assert!(config["staging"]["path"].as_str().unwrap().ends_with("/staging"));
    assert!(config["staging"]["free"].as_u64().is_some());
    core.stop.cancel();
}

/// The file of the configuration as code is applied through the page's saves, again to
/// no change; what it names is refused from the page; a problem applies nothing;
/// exclusive mode removes what it does not name.
#[tokio::test]
async fn configuration_as_code() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("quickrest.yaml");
    let ntfy = dir.path().join("ntfy");
    std::fs::write(&ntfy, "https://ntfy.example/backups\n").unwrap();
    // A secret file is its owner's alone, whatever the umask of the machine running the tests.
    std::fs::set_permissions(&ntfy, std::fs::Permissions::from_mode(0o600)).unwrap();
    let disk = dir.path().join("repos/disk");
    std::fs::create_dir_all(&disk).unwrap();
    let data = dir.path().join("data").to_string_lossy().into_owned();
    let write = |schedule: &str, extra: &str| {
        std::fs::write(
            &file,
            format!(
                "version: 1\n{extra}settings:\n  instance_name: Office\n  notify_url: {{file: {}}}\nstorages:\n  - name: Disk\n    kind: local\n    location: {}\nplans:\n  - name: Docs\n    storage: Disk\n    path: docs\n    paths: [{data}]\n    schedule: \"{schedule}\"\n    retention: {{keep_daily: 3}}\n",
                ntfy.display(),
                disk.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
    };
    write("0 3 * * *", "");
    let core = start_with(dir.path(), None, false, Some(file.clone())).await;
    let declared = Arc::clone(&core.parts.declared);
    declared.run(&core.parts, "test").await;
    assert_eq!(declared.status()["state"], "applied", "{}", declared.status());
    let config = core.parts.store.config();
    let storage = config.storages.iter().find(|s| s.name == "Disk").unwrap().clone();
    let plan = config.plans.iter().find(|p| p.name == "Docs").unwrap().clone();
    assert_eq!((plan.storage.as_str(), plan.retention.keep_daily), (storage.id.as_str(), 3));
    assert_eq!(config.settings.instance_name, "Office");
    assert_eq!(core.parts.store.vault().notify_url(), "https://ntfy.example/backups");
    assert!(
        core.parts
            .logs
            .since(0)
            .iter()
            .any(|l| l.text.contains("Configuration as code applied"))
    );

    // Again: nothing changes.
    declared.run(&core.parts, "test").await;
    assert_eq!(declared.status()["state"], "unchanged");

    // The page may not change what the file names, nor which of its repositories is the plan's own.
    let (status, _, body) = call(&core.socket, "POST", &format!("/api/v1/repos/{}/use", plan.id), &[], "").await;
    assert_eq!((status, parsed(&body)["error"].clone()), (409, json!("managed_by_file")));
    let (status, _, body) = call(
        &core.socket,
        "PUT",
        &format!("/api/v1/plans/{}", plan.id),
        &[],
        &json!({"name": "Docs", "storage": storage.id, "path": "docs", "paths": [data]}).to_string(),
    )
    .await;
    assert_eq!((status, parsed(&body)["error"].clone()), (409, json!("managed_by_file")));
    assert_eq!(
        call(&core.socket, "DELETE", &format!("/api/v1/storages/{}", storage.id), &[], "")
            .await
            .0,
        409
    );
    assert_eq!(
        call(
            &core.socket,
            "PUT",
            "/api/v1/settings",
            &[],
            &json!({"instance_name": "Home"}).to_string()
        )
        .await
        .0,
        409
    );
    assert_eq!(
        call(
            &core.socket,
            "PUT",
            "/api/v1/settings",
            &[],
            &json!({"instance_name": "Office", "ui_mode": "advanced"}).to_string()
        )
        .await
        .0,
        200
    );
    let (status, _, body) = call(&core.socket, "GET", "/api/v1/declared/export", &[], "").await;
    assert_eq!(status, 200);
    assert!(String::from_utf8_lossy(&body).contains("name: Docs"));

    // A change of the file changes the plan, its ID kept.
    write("0 2 * * *", "");
    declared.run(&core.parts, "reload").await;
    assert_eq!(declared.status()["state"], "applied");
    let changed = core.parts.store.config().plan(&plan.id).unwrap().clone();
    assert_eq!(changed.schedule, "0 2 * * *");

    // A problem: nothing is applied.
    write("0 1 * * *", "colour: blue\n");
    declared.run(&core.parts, "reload").await;
    assert_eq!(declared.status()["state"], "refused");
    assert_eq!(core.parts.store.config().plan(&plan.id).unwrap().schedule, "0 2 * * *");
    // A file that does not read keeps what it named its own.
    std::fs::write(&file, "plans: [\n").unwrap();
    declared.run(&core.parts, "reload").await;
    assert_eq!(declared.status()["state"], "refused");
    assert!(
        declared.names("plans", "Docs") && declared.names("storages", "Disk"),
        "{}",
        declared.status()
    );

    // Exclusive: a plan made in the page goes, its backups stay.
    let other =
        crate::store::tests::plan_on(&core.parts.store, dir.path(), &storage.id, "other", json!({"name": "Other"})).await;
    write("0 2 * * *", "mode: exclusive\n");
    declared.run(&core.parts, "reload").await;
    assert_eq!(declared.status()["state"], "applied", "{}", declared.status());
    assert!(core.parts.store.config().plan(&other.id).is_none());
    assert!(core.parts.store.config().plan(&plan.id).is_some());

    // A file others may write is refused.
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o666)).unwrap();
    declared.run(&core.parts, "reload").await;
    assert!(
        declared.status()["problems"][0]
            .as_str()
            .unwrap()
            .contains("written by others")
    );
    core.stop.cancel();
}

/// A storage on a disk plugged in when needed: away, its runs are refused, its plan's
/// repository waits to be made and a copy to it waits; plugged in, the repository is made
/// and the plans that write to it back up.
#[tokio::test]
async fn disk_plugged_in_when_needed() {
    let dir = tempfile::tempdir().unwrap();
    let core = start(dir.path(), None, false).await;
    let socket = &core.socket;
    let paths = crate::disks::tests::paths_in(dir.path());
    let location = dir.path().join("repos/usb");
    std::fs::create_dir_all(&location).unwrap();
    std::fs::create_dir_all(dir.path().join("data")).unwrap();
    std::fs::write(dir.path().join("data/f.txt"), "content").unwrap();
    let document =
        json!({"name": "Usb", "kind": "local", "location": location.to_string_lossy(), "disk_uuid": "2f6c1b2e-9a7d"})
            .to_string();
    let (status, _, body) = call(socket, "POST", "/api/v1/storages", &[], &document).await;
    assert_eq!(status, 201, "{}", String::from_utf8_lossy(&body));
    let body = parsed(&body);
    assert_eq!(body["tested"]["waiting"], "disk_absent");
    let usb = body["storage"]["id"].as_str().unwrap().to_string();
    assert_eq!(body["storage"]["on_plug"], true);
    let disk = crate::store::tests::local_storage(&core.parts.store, dir.path(), "Here").await;
    let data = dir.path().join("data").to_string_lossy().into_owned();
    let plan_on = |name: &str, storage: &str, replicas: Value| {
        json!({"name": name, "storage": storage, "path": name.to_lowercase(), "paths": [data], "replicas": replicas})
            .to_string()
    };
    let (status, _, body) = call(socket, "POST", "/api/v1/plans", &[], &plan_on("Docs", &usb, json!([]))).await;
    assert_eq!(status, 201);
    let docs = parsed(&body)["plan"]["id"].as_str().unwrap().to_string();
    assert_eq!(parsed(&body)["tested"][&docs]["waiting"], "disk_absent");
    let (status, _, body) = call(
        socket,
        "POST",
        "/api/v1/plans",
        &[],
        &plan_on("Mail", &disk, json!([{"storage": usb, "path": "mail"}])),
    )
    .await;
    assert_eq!(status, 201);
    let mail = parsed(&body)["plan"]["id"].as_str().unwrap().to_string();
    // Away: a run is refused, a backup copies nowhere and says so, the disks are listed.
    let (status, _, body) = call(socket, "POST", &format!("/api/v1/plans/{docs}/run"), &[], "").await;
    assert_eq!((status, parsed(&body)["error"].clone()), (409, json!("disk_absent")));
    let (status, _, body) = call(socket, "POST", &format!("/api/v1/plans/{mail}/run"), &[], "").await;
    assert_eq!(status, 202);
    let op = parsed(&body)["id"].as_i64().unwrap();
    idle(&core).await;
    let op = parsed(&call(socket, "GET", &format!("/api/v1/operations/{op}"), &[], "").await.2);
    assert_eq!(op["status"], SUCCESS, "{op}");
    assert_eq!(op["summary"]["replicas"][0]["waiting"], "disk_absent");
    // A success all the same: that the copy lacks it is told beside.
    let copy_now = async || {
        let status = parsed(&call(socket, "GET", "/api/v1/status", &[], "").await.2);
        let plan = status["plans"]
            .as_array()
            .unwrap()
            .iter()
            .find(|plan| plan["id"] == json!(mail))
            .unwrap()
            .clone();
        plan["copies"][0].clone()
    };
    let copy = copy_now().await;
    let made = op["started"].as_f64().unwrap();
    let lacks = copy["lacks"].as_f64().unwrap();
    assert!((made - 1.0..made + 60.0).contains(&lacks), "{copy} of {made}");
    assert_eq!((&copy["has"], &copy["behind"]), (&Value::Null, &json!(false)));
    let listed = parsed(&call(socket, "GET", "/api/v1/disks", &[], "").await.2);
    assert_eq!(listed["disks"], Value::Null);
    for uri in [
        format!("/api/v1/repos/{docs}/snapshots"),
        format!("/api/v1/storages/{usb}/folders"),
    ] {
        let (status, _, body) = call(socket, "GET", &uri, &[], "").await;
        assert_eq!((status, parsed(&body)["error"].clone()), (409, json!("disk_absent")), "{uri}");
    }
    // Nor does its copy there take the place of the repository of a plan.
    let copy = core.parts.store.config().plan(&mail).unwrap().replicas[0].id.clone();
    let (status, _, body) = call(socket, "POST", &format!("/api/v1/repos/{copy}/use"), &[], "").await;
    assert_eq!((status, parsed(&body)["error"].clone()), (409, json!("disk_absent")));
    // Plugged in: listed with its storage, its plan's repository made, both plans backed up.
    crate::disks::tests::usb(&paths, "sdb1", 17, "2f6c1b2e-9a7d");
    let listed = parsed(&call(socket, "GET", "/api/v1/disks", &[], "").await.2);
    assert_eq!(
        (listed["disks"][0]["uuid"].clone(), listed["disks"][0]["storage"].clone()),
        (json!("2f6c1b2e-9a7d"), json!(usb))
    );
    // Plugged in but not mounted at its folder: nothing is tested, created or written there.
    let (_, _, body) = call(socket, "POST", &format!("/api/v1/storages/{usb}/test"), &[], "").await;
    assert_eq!(parsed(&body)["code"], "disk_not_mounted", "{}", parsed(&body));
    let (_, _, body) = call(
        socket,
        "POST",
        &format!("/api/v1/repos/{docs}/test"),
        &[],
        "{\"create\": true}",
    )
    .await;
    assert_eq!(parsed(&body)["code"], "disk_not_mounted");
    assert!(!location.join("docs/config").exists());
    let (status, _, body) = call(socket, "GET", &format!("/api/v1/storages/{usb}/folders"), &[], "").await;
    assert_eq!((status, parsed(&body)["error"].clone()), (409, json!("disk_not_mounted")));
    let (status, _, body) = call(socket, "POST", &format!("/api/v1/plans/{docs}/run"), &[], "").await;
    assert_eq!(status, 202);
    let op = parsed(&body)["id"].as_i64().unwrap();
    idle(&core).await;
    let op = parsed(&call(socket, "GET", &format!("/api/v1/operations/{op}"), &[], "").await.2);
    assert_eq!(op["error_code"], "disk_not_mounted", "{op}");
    // Mounted.
    std::fs::write(
        &paths.mountinfo,
        format!("81 1 8:17 / {} rw - ext4 /dev/sdb1 rw\n", location.to_string_lossy()),
    )
    .unwrap();
    let storage = core.parts.store.config().storage(&usb).unwrap().clone();
    Arc::clone(&core.parts.disks).plug(&core.parts, &storage).await;
    assert_eq!(core.parts.store.tested("repo", &docs)["state"], "ok");
    idle(&core).await;
    let ops = parsed(&call(socket, "GET", "/api/v1/operations?limit=10", &[], "").await.2);
    let plugged: Vec<(Value, Value)> = ops
        .as_array()
        .unwrap()
        .iter()
        .filter(|o| o["trigger"] == "plug")
        .map(|o| (o["plan"].clone(), o["status"].clone()))
        .collect();
    assert_eq!(plugged.len(), 2, "{ops}");
    assert!(plugged.iter().all(|(_, status)| status == SUCCESS), "{ops}");
    // It has everything now; and nobody was told, for it was never away for so long.
    let copy = copy_now().await;
    assert!(copy["has"].as_f64().unwrap() > lacks, "{copy} after {lacks}");
    assert_eq!((&copy["lacks"], &copy["behind"]), (&Value::Null, &json!(false)), "{copy}");
    // Away for a month and more: the plan, the report and the metrics say it, each backup being a success.
    let id = copy["repo"].as_str().unwrap();
    let month = json!({"has": 1_000_000_000_i64, "lacks": 2_000_000_000_i64});
    core.parts
        .history
        .set_meta(&format!("copy:{id}"), &month.to_string())
        .unwrap();
    assert_eq!(copy_now().await["behind"], true);
    let board = parsed(&call(socket, "GET", "/api/v1/dashboard", &[], "").await.2);
    let state = |plan: &str| {
        board["plans"]
            .as_array()
            .unwrap()
            .iter()
            .find(|one| one["id"] == plan)
            .unwrap()["state"]
            .clone()
    };
    assert_eq!((state(&mail), state(&docs)), (json!("behind"), json!("manual")), "{board}");
    let report = parsed(&call(socket, "GET", "/api/v1/report", &[], "").await.2);
    let of_mail = report["plans"]
        .as_array()
        .unwrap()
        .iter()
        .find(|one| one["id"] == json!(mail))
        .unwrap();
    let told: Vec<(Value, Value)> = of_mail["copies"]
        .as_array()
        .unwrap()
        .iter()
        .map(|one| (one["main"].clone(), one["behind"].clone()))
        .collect();
    assert_eq!(told, [(json!(true), Value::Null), (json!(false), json!(true))]);
    let metrics = String::from_utf8(call(socket, "GET", "/metrics", &[], "").await.2).unwrap();
    let labels = format!("{{plan=\"Mail\",repo=\"Mail → Usb\",id=\"{id}\"}}");
    for line in [
        format!("quickrest_copy_behind{labels} 1\n"),
        format!("quickrest_copy_newest_timestamp_seconds{labels} 1\n"),
    ] {
        assert!(metrics.contains(&line), "{line} in {metrics}");
    }
    core.parts.history.set_meta(&format!("copy:{id}"), "{}").unwrap();
    // The end of the plug: flushed, not mounted (so it can be unplugged), in the status.
    std::fs::write(&paths.mountinfo, "").unwrap();
    // Up to 30 s: the flush (syncfs) waits for the whole filesystem, slow on a busy runner.
    for _ in 0..1500 {
        if !core.parts.disks.status(&core.parts.store.config())[&usb]["last"].is_null() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let status = parsed(&call(socket, "GET", "/api/v1/status", &[], "").await.2);
    assert_eq!(status["disks"][&usb]["last"]["ok"], 2, "{}", status["disks"]);
    assert_eq!(status["disks"][&usb]["last"]["unmounted"], true);
    assert!(
        core.parts
            .logs
            .since(0)
            .iter()
            .any(|l| l.text.contains("Usb: 2 backups done, 0 failed; it can be unplugged"))
    );
    // Away again when its restore tests are due: they are not made then, and are when it is back, of
    // the copy too; those of the storage that was there all the time are not.
    crate::disks::tests::unplug(&paths, "sdb1", 17);
    assert!(core.parts.engine.waits_for_disk(&docs).is_some());
    let copy = core.parts.store.config().plan(&mail).unwrap().replicas[0].id.clone();
    let ran = |repo: &str| core.parts.history.get_meta(&format!("ran:verify:{repo}")).unwrap();
    for repo in [&docs, &copy, &mail] {
        core.parts.history.set_meta(&format!("ran:verify:{repo}"), "0").unwrap();
    }
    let scheduler = crate::scheduler::Scheduler::new(Arc::clone(&core.parts.engine), None);
    scheduler.missed().await;
    idle(&core).await;
    assert_eq!((ran(&docs).as_deref(), ran(&copy).as_deref()), (Some("0"), Some("0")));
    assert_ne!(ran(&mail).as_deref(), Some("0"), "its storage is here");
    // One that is due again there is the schedule's, not the plug's of another disk.
    core.parts.history.set_meta(&format!("ran:verify:{mail}"), "0").unwrap();
    crate::disks::tests::usb(&paths, "sdb1", 17, "2f6c1b2e-9a7d");
    std::fs::write(
        &paths.mountinfo,
        format!("81 1 8:17 / {} rw - ext4 /dev/sdb1 rw\n", location.to_string_lossy()),
    )
    .unwrap();
    let last = core.parts.history.list(&history::Filter::default(), None, 1).unwrap()[0].id;
    Arc::clone(&core.parts.disks).plug(&core.parts, &storage).await;
    idle(&core).await;
    let ops = parsed(&call(socket, "GET", "/api/v1/operations?limit=10", &[], "").await.2);
    let mut made: Vec<(String, String)> = ops
        .as_array()
        .unwrap()
        .iter()
        .filter(|op| op["id"].as_i64().unwrap() > last)
        .map(|op| {
            assert_eq!((&op["trigger"], &op["status"]), (&json!("plug"), &json!(SUCCESS)), "{ops}");
            (op["kind"].as_str().unwrap().into(), op["repo"].as_str().unwrap().into())
        })
        .collect();
    made.sort();
    let mut wanted = vec![
        ("backup".to_string(), docs.clone()),
        ("backup".into(), mail.clone()),
        ("verify".into(), docs.clone()),
        ("verify".into(), copy.clone()),
    ];
    wanted.sort();
    assert_eq!(made, wanted, "{ops}");
    assert!([&docs, &copy].iter().all(|repo| ran(repo).as_deref() != Some("0")));
    // A backup whose copy on this disk could not be made is not among those done, though it is a warning: who reads
    // that the disk can be unplugged would take away one without it.
    let mounted = std::fs::read_to_string(&paths.mountinfo).unwrap();
    let told = async |plugs: usize| {
        std::fs::write(&paths.mountinfo, "").unwrap();
        for _ in 0..1500 {
            let logs = core.parts.logs.since(0).into_iter().map(|line| line.text);
            let ended: Vec<String> = logs
                .filter(|text| text.starts_with("Usb: ") && text.contains(" failed; "))
                .collect();
            if ended.len() == plugs {
                return ended.last().unwrap().clone();
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("not told of {plugs} plugs");
    };
    assert_eq!(told(2).await, "Usb: 2 backups done, 0 failed; it can be unplugged");
    std::fs::write(&paths.mountinfo, &mounted).unwrap();
    std::fs::rename(location.join("mail"), location.join("mail-elsewhere")).unwrap();
    Arc::clone(&core.parts.disks).plug(&core.parts, &storage).await;
    idle(&core).await;
    assert_eq!(told(3).await, "Usb: 1 backups done, 1 failed; it can be unplugged");
    let backups = parsed(&call(socket, "GET", "/api/v1/operations?limit=2", &[], "").await.2);
    let of_mail = backups
        .as_array()
        .unwrap()
        .iter()
        .find(|op| op["plan"] == json!(mail))
        .unwrap();
    assert_eq!(
        (&of_mail["status"], &of_mail["error_code"]),
        (&json!(WARNING), &json!("replica_failed"))
    );
    // Nor is it said while one that was at work there before still makes its copy, to which that of the plug leaves its
    // own.
    std::fs::rename(location.join("mail-elsewhere"), location.join("mail")).unwrap();
    std::fs::write(&paths.mountinfo, &mounted).unwrap();
    let copying = dir.path().join("copy-waits");
    std::fs::write(&copying, "").unwrap();
    let (_, _, body) = call(socket, "POST", &format!("/api/v1/plans/{mail}/run"), &[], "").await;
    let before = parsed(&body)["id"].clone();
    let phase = || {
        let under_way = core.parts.engine.status("");
        let before = under_way.iter().find(|op| op["id"] == before);
        before.map(|op| op["progress"]["phase"].clone())
    };
    while phase() != Some(json!("replicas")) {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    Arc::clone(&core.parts.disks).plug(&core.parts, &storage).await;
    while core.parts.engine.active_count() > 1 {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    std::fs::write(&paths.mountinfo, "").unwrap();
    tokio::time::sleep(Duration::from_millis(400)).await;
    let lines = core.parts.logs.since(0).into_iter().map(|line| line.text);
    assert_eq!(
        lines
            .filter(|text| text.starts_with("Usb: ") && text.contains(" failed; "))
            .count(),
        3
    );
    std::fs::write(&paths.mountinfo, &mounted).unwrap();
    std::fs::remove_file(&copying).unwrap();
    idle(&core).await;
    assert_eq!(told(4).await, "Usb: 2 backups done, 0 failed; it can be unplugged");
}

/// Roles: a viewer reads and changes nothing, an operator runs, a restorer browses, and a
/// token kept to one plan reaches that plan's paths and operations only.
#[tokio::test]
async fn roles_and_scopes() {
    let dir = tempfile::tempdir().unwrap();
    let core = start(dir.path(), None, false).await;
    let socket = &core.socket;
    crate::store::tests::local_storage(&core.parts.store, dir.path(), "Here").await;
    let storage = core.parts.store.config().storages[0].id.clone();
    std::fs::create_dir_all(dir.path().join("data")).unwrap();
    let data = dir.path().join("data").to_string_lossy().into_owned();
    let plan = |name: &str| json!({"name": name, "storage": storage, "path": name, "paths": [data]}).to_string();
    let (status, _, body) = call(socket, "POST", "/api/v1/plans", &[], &plan("One")).await;
    assert_eq!(status, 201);
    let one = parsed(&body)["plan"]["id"].as_str().unwrap().to_string();
    let (_, _, body) = call(socket, "POST", "/api/v1/plans", &[], &plan("Two")).await;
    let two = parsed(&body)["plan"]["id"].as_str().unwrap().to_string();

    let viewer = [(HEADER_ROLES, "viewer")];
    assert_eq!(call(socket, "GET", "/api/v1/status", &viewer, "").await.0, 200);
    assert_eq!(call(socket, "GET", "/api/v1/config", &viewer, "").await.0, 200);
    let (status, _, body) = call(socket, "PUT", "/api/v1/settings", &viewer, "{}").await;
    assert_eq!((status, parsed(&body)["error"].clone()), (403, json!("role_forbidden")));
    assert_eq!(
        call(socket, "POST", &format!("/api/v1/plans/{one}/run"), &viewer, "").await.0,
        403
    );
    assert_eq!(call(socket, "GET", "/api/v1/browse?path=/", &viewer, "").await.0, 403);
    assert_eq!(
        call(
            socket,
            "GET",
            &format!("/api/v1/repos/{one}/ls?snapshot=abcdef12&path=/"),
            &viewer,
            ""
        )
        .await
        .0,
        403
    );
    // A header naming no role gives none.
    assert_eq!(
        call(socket, "GET", "/api/v1/status", &[(HEADER_ROLES, "root")], "").await.0,
        403
    );

    let operator = [(HEADER_ROLES, "operator")];
    let (status, _, body) = call(socket, "POST", &format!("/api/v1/plans/{one}/run"), &operator, "").await;
    assert_eq!(status, 202, "{}", String::from_utf8_lossy(&body));
    let op = parsed(&body)["id"].as_i64().unwrap();
    assert_eq!(
        call(socket, "POST", &format!("/api/v1/plans/{one}/command"), &operator, "{}")
            .await
            .0,
        403
    );
    assert_eq!(
        call(socket, "DELETE", &format!("/api/v1/plans/{two}"), &operator, "").await.0,
        403
    );
    let restorer = [(HEADER_ROLES, "viewer,restorer")];
    assert_ne!(
        call(
            socket,
            "GET",
            &format!("/api/v1/repos/{one}/ls?snapshot=abcdef12&path=/"),
            &restorer,
            ""
        )
        .await
        .0,
        403
    );
    assert_eq!(
        call(socket, "POST", &format!("/api/v1/plans/{one}/run"), &restorer, "")
            .await
            .0,
        403
    );

    // A token kept to plan one.
    let token = [(HEADER_ROLES, "operator"), (HEADER_PLANS, one.as_str())];
    assert_eq!(call(socket, "GET", "/api/v1/status", &token, "").await.0, 403);
    assert_eq!(call(socket, "GET", "/api/v1/operations", &token, "").await.0, 403);
    let (status, _, body) = call(socket, "POST", &format!("/api/v1/plans/{two}/run"), &token, "").await;
    assert_eq!((status, parsed(&body)["error"].clone()), (403, json!("token_out_of_scope")));
    assert_eq!(
        call(socket, "GET", &format!("/api/v1/repos/{two}/snapshots"), &token, "")
            .await
            .0,
        403
    );
    assert_eq!(
        call(socket, "GET", &format!("/api/v1/repos/{one}/snapshots"), &token, "")
            .await
            .0,
        200
    );
    assert_eq!(
        call(socket, "GET", &format!("/api/v1/operations/{op}"), &token, "").await.0,
        200
    );
    let (status, _, body) = call(socket, "POST", &format!("/api/v1/plans/{two}/run"), &operator, "").await;
    assert_eq!(status, 202);
    let other = parsed(&body)["id"].as_i64().unwrap();
    assert_eq!(
        call(socket, "GET", &format!("/api/v1/operations/{other}"), &token, "")
            .await
            .0,
        404
    );
    assert_eq!(
        call(socket, "POST", &format!("/api/v1/operations/{other}/cancel"), &token, "")
            .await
            .0,
        404
    );
    // Every change is audited with who sent it.
    let (status, ..) = call(
        socket,
        "POST",
        &format!("/api/v1/operations/{other}/cancel"),
        &[(HEADER_ROLES, "operator"), (HEADER_USER, "token:ci")],
        "",
    )
    .await;
    assert!(status == 200 || status == 404);
    assert!(
        core.parts
            .logs
            .since(0)
            .iter()
            .any(|l| l.source == SOURCE_AUDIT && l.text.contains("\"token:ci\""))
    );
}

/// Who may only restore may stop a restore that they asked for: not the one of somebody else, nor anything else that
/// runs. An operator stops any.
#[tokio::test]
async fn a_restorer_stops_a_restore_of_their_own() {
    let dir = tempfile::tempdir().unwrap();
    let core = start(dir.path(), None, false).await;
    let socket = &core.socket;
    let disk = crate::store::tests::local_storage(&core.parts.store, dir.path(), "disk").await;
    let (data, root) = (dir.path().join("data"), dir.path().join("restore"));
    std::fs::write(data.join("a.txt"), "one").unwrap();
    let document = json!({"name": "Docs", "storage": disk, "path": "docs", "paths": [data]}).to_string();
    let (_, _, body) = call(socket, "POST", "/api/v1/plans", &[], &document).await;
    let plan = parsed(&body)["plan"]["id"].as_str().unwrap().to_string();
    idle(&core).await;
    let ask = async |path: String, roles: &str, who: &str, body: Value| {
        let headers = [(HEADER_ROLES, roles), (HEADER_USER, who)];
        let (status, _, body) = call(socket, "POST", &path, &headers, &body.to_string()).await;
        assert_eq!(status, 202, "{path}: {}", String::from_utf8_lossy(&body));
        parsed(&body)["id"].as_i64().unwrap()
    };
    let restore = async |who: &str, name: &str| {
        let what = json!({"snapshot": "latest", "paths": [data], "root": root, "name": name});
        ask(format!("/api/v1/repos/{plan}/restore"), "restorer", who, what).await
    };
    let stop = async |id: i64, roles: &str, who: &str| {
        let headers = [(HEADER_ROLES, roles), (HEADER_USER, who)];
        let (status, _, body) = call(socket, "POST", &format!("/api/v1/operations/{id}/cancel"), &headers, "").await;
        (status, parsed(&body)["error"].clone())
    };
    let theirs = async |who: &str| {
        let headers = [(HEADER_ROLES, "restorer"), (HEADER_USER, who)];
        let (_, _, body) = call(socket, "GET", "/api/v1/status", &headers, "").await;
        let told = parsed(&body)["operations"].as_array().unwrap().clone();
        told.iter().map(|op| op["yours"].clone()).collect::<Vec<_>>()
    };
    let refused = (403, json!("role_forbidden"));
    let run = format!("/api/v1/plans/{plan}/run");
    ask(run.clone(), "operator", "ann", Value::Null).await;
    idle(&core).await;

    let held = |command: &str| dir.path().join(format!("{command}-waits"));
    std::fs::write(held("restore"), "").unwrap();
    let one = restore("ann", "one").await;
    assert_eq!(
        (theirs("ann").await, theirs("bob").await),
        (vec![json!(true)], vec![json!(false)])
    );
    for (roles, who) in [("restorer", "bob"), ("viewer", "ann"), ("restorer", "Ann")] {
        assert_eq!(stop(one, roles, who).await, refused, "{roles} {who}");
    }
    assert!(core.parts.engine.active(one).is_some());
    assert_eq!(stop(one, "restorer", "ann").await, (200, Value::Null));
    let ended = |id: i64| core.parts.history.get(id).unwrap().unwrap().row.status;
    assert_eq!(ended(one), "cancelled");
    // Of somebody who only restores, by who runs the backups.
    let two = restore("bob", "two").await;
    assert_eq!(stop(two, "operator", "cid").await, (200, Value::Null));
    assert_eq!(ended(two), "cancelled");
    // A backup is not theirs to stop, though they had asked for it when they could.
    std::fs::write(held("backup"), "").unwrap();
    let backup = ask(run, "operator", "ann", Value::Null).await;
    assert_eq!(theirs("ann").await, [json!(false)]);
    assert_eq!(stop(backup, "restorer", "ann").await, refused);
    assert_eq!(stop(backup, "operator", "ann").await, (200, Value::Null));
    // One that is over, or never was, is not there for anybody.
    assert_eq!(stop(one, "restorer", "ann").await, (404, json!("not_found")));
}

/// An operation is told as ended once the history has it: what is asked next, how its plan is or
/// the same operation again, finds it ended too.
#[tokio::test]
async fn an_end_is_told_once_it_is_written() {
    let dir = tempfile::tempdir().unwrap();
    let core = start(dir.path(), None, false).await;
    let socket = &core.socket;
    let location = dir.path().join("repos/disk");
    std::fs::create_dir_all(&location).unwrap();
    std::fs::create_dir_all(dir.path().join("data")).unwrap();
    std::fs::write(dir.path().join("data/a.txt"), "a").unwrap();
    let storage = json!({"name": "Disk", "kind": "local", "location": location.to_string_lossy()});
    let (_, _, body) = call(socket, "POST", "/api/v1/storages", &[], &storage.to_string()).await;
    let storage = parsed(&body)["storage"]["id"].clone();
    let plan =
        json!({"name": "Data", "storage": storage, "path": "main", "paths": [dir.path().join("data").to_string_lossy()]});
    assert_eq!(call(socket, "POST", "/api/v1/plans", &[], &plan.to_string()).await.0, 201);
    let id = core.parts.store.config().plans[0].id.clone();
    let backup = format!("/api/v1/plans/{id}/run");
    // What is left to do after its end is held up: the lists of snapshots cannot be dropped.
    let (release, released) = std::sync::mpsc::channel::<()>();
    let (holds, held) = std::sync::mpsc::channel();
    let lists = Arc::clone(&core.parts.engine.lists);
    let holder = std::thread::spawn(move || {
        let _count = lists.lock().unwrap();
        holds.send(()).unwrap();
        released.recv().unwrap();
    });
    held.recv().unwrap();
    let (status, _, body) = call(socket, "POST", &backup, &[], "").await;
    assert_eq!(status, 202, "{}", parsed(&body));
    let id = parsed(&body)["id"].as_i64().unwrap();
    let op = core.parts.engine.active(id).unwrap();
    for _ in 0..1000 {
        if op.status() == crate::history::SUCCESS {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(op.status(), crate::history::SUCCESS);
    let free = std::sync::atomic::AtomicBool::new(false);
    let is_free = || free.load(std::sync::atomic::Ordering::SeqCst);
    let ask = async {
        let (_, _, body) = call(socket, "GET", &format!("/api/v1/operations/{id}"), &[], "").await;
        assert_eq!((parsed(&body)["status"].clone(), is_free()), (json!("success"), true));
        let record = core.parts.history.get(id).unwrap().unwrap();
        assert_eq!(record.row.status, crate::history::SUCCESS, "the history has it");
    };
    let again = async { call(socket, "POST", &backup, &[], "").await.0 };
    let let_go = async {
        tokio::time::sleep(Duration::from_millis(500)).await;
        free.store(true, std::sync::atomic::Ordering::SeqCst);
        release.send(()).unwrap();
    };
    let (again, (), ()) = tokio::join!(again, ask, let_go);
    assert_eq!(again, 202, "not taken for the one that ended");
    holder.join().unwrap();
    idle(&core).await;
}

/// The folder of a storage that is not there: of a new one nothing is wrong, since the first plan makes it; of one that a
/// plan uses it is lost, and so is one under a root that is not there itself.
#[tokio::test]
async fn a_folder_that_is_not_there_yet_is_ready() {
    let dir = tempfile::tempdir().unwrap();
    let core = start(dir.path(), None, false).await;
    let socket = &core.socket;
    let place = |name: &str| dir.path().join(name).to_string_lossy().into_owned();
    let document = json!({"name": "Disk", "kind": "local", "location": place("repos/new/disk")});
    let (_, _, body) = call(socket, "POST", "/api/v1/storages", &[], &document.to_string()).await;
    let id = parsed(&body)["storage"]["id"].as_str().unwrap().to_string();
    let test = format!("/api/v1/storages/{id}/test");
    let tested = async || {
        let told = parsed(&call(socket, "POST", &test, &[], "").await.2);
        (told["state"].clone(), told["code"].clone())
    };
    assert_eq!(tested().await, (json!("ok"), json!("storage_new")));
    std::fs::rename(place("repos"), place("away")).unwrap();
    assert_eq!(tested().await, (json!("failed"), json!("storage_missing")));
    std::fs::rename(place("away"), place("repos")).unwrap();
    core.parts.store.set_global_key("global-key-123").await.unwrap();
    std::fs::create_dir_all(place("data")).unwrap();
    let plan = json!({"name": "Data", "storage": id, "path": "data", "paths": [place("data")]});
    assert_eq!(call(socket, "POST", "/api/v1/plans", &[], &plan.to_string()).await.0, 201);
    assert_eq!(tested().await, (json!("ok"), json!("")));
    std::fs::remove_dir_all(place("repos/new")).unwrap();
    assert_eq!(tested().await, (json!("failed"), json!("storage_missing")));
}

/// In a container where nothing was mounted there, the folders where a repository or a restore may go are told as
/// inside it, and so is a storage in one of them; not one that has a disk of its own.
#[tokio::test]
async fn a_storage_inside_the_container_is_told() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("disks")).unwrap();
    std::fs::write(dir.path().join("disks/contained"), "").unwrap();
    let core = start(dir.path(), None, false).await;
    let socket = &core.socket;
    let place = |name: &str| dir.path().join(name).to_string_lossy().into_owned();
    let mountinfo = crate::disks::tests::paths_in(dir.path()).mountinfo;
    let real = |name: &str| std::fs::canonicalize(dir.path().join(name)).unwrap();
    std::fs::create_dir_all(dir.path().join("repos/given")).unwrap();
    let mounted = format!(
        "30 1 0:52 / / rw - overlay overlay rw\n31 30 8:1 /srv {} rw - ext4 /dev/sda1 rw\n",
        real("repos/given").display()
    );
    std::fs::write(&mountinfo, &mounted).unwrap();
    for name in ["given", "own"] {
        let document = json!({"name": name, "kind": "local", "location": place(&format!("repos/{name}"))});
        assert_eq!(
            call(socket, "POST", "/api/v1/storages", &[], &document.to_string()).await.0,
            201
        );
    }
    let told = async || parsed(&call(socket, "GET", "/api/v1/config", &[], "").await.2);
    let config = told().await;
    let inside = |config: &Value| -> Vec<bool> {
        let of = |storage: &Value| storage["inside"].as_bool().unwrap();
        config["storages"].as_array().unwrap().iter().map(of).collect()
    };
    assert_eq!(inside(&config), [false, true]);
    let roots = &config["roots"];
    assert!(roots["inside"].as_array().unwrap().contains(&roots["repo"][0]), "{roots}");
    // With all of them mounted nothing is said of it.
    let whole = format!("{mounted}32 30 8:1 /all {} rw - ext4 /dev/sda1 rw\n", real(".").display());
    std::fs::write(&mountinfo, whole).unwrap();
    let config = told().await;
    assert_eq!(
        (inside(&config), &config["roots"]["inside"]),
        (vec![false, false], &json!([]))
    );
}

/// What the files of a plan being written have in common with each storage is told, with the
/// folders that make it so, and what nobody can tell; asked by an admin only. The storages that
/// are off this machine are told by the configuration and by the report.
#[tokio::test]
async fn a_storage_on_the_disk_of_the_files_is_told() {
    let dir = tempfile::tempdir().unwrap();
    let core = start(dir.path(), None, false).await;
    let socket = &core.socket;
    let place = |name: &str| dir.path().join(name).to_string_lossy().into_owned();
    for name in [
        "data/docs",
        "data/photos",
        "data/nas",
        "repos/near",
        "repos/far",
        "repos/usb",
        "repos/nas",
    ] {
        std::fs::create_dir_all(dir.path().join(name)).unwrap();
    }
    // Two disks, and a share of a server: what the mounts of the machine say.
    let disks = crate::disks::tests::paths_in(dir.path());
    crate::disks::tests::plug_in(&disks, "sda", 0, &[]);
    crate::disks::tests::plug_in(&disks, "sdb", 16, &[]);
    let line = |number: &str, point: &str, fs: &str, source: &str| format!("30 1 {number} / {point} rw - {fs} {source} rw\n");
    let mounts = [
        line("8:0", "/", "ext4", "/dev/sda"),
        line("8:16", &place("data/photos"), "ext4", "/dev/sdb"),
        line("8:16", &place("repos/far"), "ext4", "/dev/sdb"),
        line("0:60", &place("data/nas"), "nfs4", "192.0.2.10:/export"),
        line("0:61", &place("repos/nas"), "nfs4", "192.0.2.10:/backup"),
    ];
    std::fs::write(&disks.mountinfo, mounts.concat()).unwrap();
    let mut ids = std::collections::BTreeMap::new();
    for (name, document) in [
        ("near", json!({"kind": "local", "location": place("repos/near")})),
        ("far", json!({"kind": "local", "location": place("repos/far")})),
        (
            "usb",
            json!({"kind": "local", "location": place("repos/usb"), "disk_uuid": "1234-ABCD"}),
        ),
        ("share", json!({"kind": "local", "location": place("repos/nas")})),
        (
            "nas",
            json!({"kind": "rclone", "rclone_type": "sftp", "options": {"host": "192.0.2.10", "user": "me"}}),
        ),
        (
            "other",
            json!({"kind": "rclone", "rclone_type": "sftp", "options": {"host": "192.0.2.20", "user": "me"}}),
        ),
        ("mine", json!({"kind": "rest", "location": "http://127.0.0.1:1/"})),
    ] {
        let mut document = document;
        document["name"] = json!(name);
        let (status, _, body) = call(socket, "POST", "/api/v1/storages", &[], &document.to_string()).await;
        assert_eq!(status, 201, "{}", parsed(&body));
        ids.insert(name, parsed(&body)["storage"]["id"].as_str().unwrap().to_string());
    }
    // What is told of each storage ("near: disk docs"), those with nothing in common left out;
    // and whether the files are off this machine.
    let ask = async |body: Value| {
        let (status, _, body) = call(socket, "POST", "/api/v1/plans/same-disk", &[], &body.to_string()).await;
        let told = parsed(&body);
        assert_eq!(
            (status, told["storages"].as_object().unwrap().len()),
            (200, ids.len()),
            "{told}"
        );
        let mut said = Vec::new();
        for (name, id) in &ids {
            let one = &told["storages"][id];
            let mut words = vec![format!("{name}:"), one["same"].as_str().unwrap().to_string()];
            for (list, mark) in [("folders", ""), ("unknown", "?")] {
                for folder in one[list].as_array().unwrap() {
                    words.push(format!("{mark}{}", folder.as_str().unwrap().rsplit('/').next().unwrap()));
                }
            }
            if words[1] != "none" {
                said.push(words.join(" "));
            }
        }
        (said.join(", "), told["offsite"].as_bool().unwrap())
    };
    let [docs, photos, nas] = ["data/docs", "data/photos", "data/nas"].map(place);
    // Of a server that is this very machine nobody can tell; a disk that is away is apart.
    let said = async |body: Value, words: &str, offsite: bool| {
        assert_eq!(ask(body.clone()).await, (words.to_string(), offsite), "{body}");
    };
    said(json!({"paths": [docs]}), "mine: unknown ?docs, near: disk docs", false).await;
    said(
        json!({"paths": [docs, photos, format!("{docs}/")]}),
        "far: disk photos, mine: unknown ?docs ?photos, near: disk docs",
        false,
    )
    .await;
    said(json!({"paths": [nas]}), "nas: server nas, share: server nas", true).await;
    said(
        json!({"paths": [nas, docs]}),
        "mine: unknown ?docs, nas: server nas, near: disk docs, share: server nas",
        false,
    )
    .await;
    // A link is where it leads to.
    std::os::unix::fs::symlink(&photos, place("data/album")).unwrap();
    said(
        json!({"paths": [place("data/album")]}),
        "far: disk album, mine: unknown ?album",
        false,
    )
    .await;
    // The files of a storage: that one, and what it stands on.
    said(json!({"source": ids["nas"]}), "nas: storage, share: server", true).await;
    said(json!({"source": ids["near"]}), "mine: unknown, near: storage", false).await;
    // None at all, or none written as a path: nobody can tell of any storage. So it is of a
    // folder that is not there, or is or leads outside the roots, and of nothing else beside it.
    let of_all = |mark: &str| {
        let each: Vec<String> = ids.keys().map(|name| format!("{name}: unknown{mark}")).collect();
        each.join(", ")
    };
    for odd in [
        json!({}),
        json!({"paths": null, "source": "nobody"}),
        json!({"paths": "x", "source": 7}),
        json!({"paths": [7, "", "relative", format!("{docs}/../photos")]}),
    ] {
        said(odd, &of_all(""), false).await;
    }
    std::os::unix::fs::symlink(place("repos/far"), place("data/out")).unwrap();
    for (path, mark) in [
        (place("data/gone"), " ?gone"),
        (place("data/out"), " ?out"),
        ("/etc".into(), " ?etc"),
        (place("repos/near"), " ?near"),
    ] {
        said(json!({"paths": [path]}), &of_all(mark), false).await;
    }
    said(
        json!({"paths": [place("data/gone"), docs]}),
        "far: unknown ?gone, mine: unknown ?gone ?docs, nas: unknown ?gone, near: disk docs ?gone, other: unknown ?gone, \
         share: unknown ?gone, usb: unknown ?gone",
        false,
    )
    .await;
    // Plugged in, the disk is one as the others, mounted or not.
    crate::disks::tests::plug_in(&disks, "sdb", 16, &[("ID_FS_UUID", "1234-abcd")]);
    said(
        json!({"paths": [photos]}),
        "far: disk photos, mine: unknown ?photos, usb: disk photos",
        false,
    )
    .await;
    // While another look goes on nothing is told; and who is no admin does not ask.
    let taken = core.parts.turns.ground.place.try_acquire().unwrap();
    let body = json!({"paths": [docs]}).to_string();
    let (status, _, told) = call(socket, "POST", "/api/v1/plans/same-disk", &[], &body).await;
    assert_eq!((status, parsed(&told)), (200, json!({"offsite": false, "storages": {}})));
    drop(taken);
    for roles in ["viewer", "operator", "restorer"] {
        let headers = [(HEADER_ROLES, roles)];
        assert_eq!(call(socket, "POST", "/api/v1/plans/same-disk", &headers, &body).await.0, 403);
    }
    // Off this machine: a server, and a folder that is a share of one; not this machine's own.
    let told = parsed(&call(socket, "GET", "/api/v1/config", &[], "").await.2);
    let mut off: Vec<&str> = Vec::new();
    for storage in told["storages"].as_array().unwrap() {
        if storage["offsite"].as_bool().unwrap() {
            off.push(storage["name"].as_str().unwrap());
        }
    }
    off.sort_unstable();
    assert_eq!(off, ["nas", "other", "share"]);
    // The report tells the copies of a plan by the same rule.
    let plan = json!({"name": "Docs", "storage": ids["near"], "path": "docs", "paths": [docs], "schedule": "",
        "replicas": [{"storage": ids["share"], "path": "docs"}, {"storage": ids["mine"], "path": "docs"}]});
    let (status, _, body) = call(socket, "POST", "/api/v1/plans", &[], &plan.to_string()).await;
    assert_eq!(status, 201, "{}", parsed(&body));
    let report = parsed(&call(socket, "GET", "/api/v1/report", &[], "").await.2);
    let mut copies: Vec<String> = Vec::new();
    for copy in report["plans"][0]["copies"].as_array().unwrap() {
        copies.push(format!("{} {}", copy["storage"].as_str().unwrap(), copy["offsite"]));
    }
    copies.sort_unstable();
    assert_eq!(copies, ["mine false", "near false", "share true"]);
}

/// A history that could not be read is a new one: the page says so, and where the old one is, for a week.
#[tokio::test]
async fn a_history_begun_again_is_told_for_a_week() {
    let dir = tempfile::tempdir().unwrap();
    let told = async |core: &Core| {
        let status = parsed(&call(&core.socket, "GET", "/api/v1/status", &[], "").await.2);
        status["checks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|check| check["code"] == "history_damaged")
    };
    let core = start(dir.path(), None, false).await;
    assert!(!told(&core).await);
    let other = tempfile::tempdir().unwrap();
    std::fs::write(other.path().join("history.db"), "what a power cut left of a database").unwrap();
    let core = start(other.path(), None, false).await;
    assert!(told(&core).await);
    let system = parsed(&call(&core.socket, "GET", "/api/v1/system", &[], "").await.2);
    assert_eq!(
        system["checks"][1],
        json!({"code": "history_damaged", "params": {"file": "history.db.broken"}})
    );
    assert!(other.path().join("history.db.broken").is_file());
    let day = 86400.0;
    assert!(damage(Some(1000.0), 1000.0 + 6.9 * day).is_some());
    assert_eq!(damage(Some(1000.0), 1000.0 + 7.1 * day), None);
    assert_eq!(damage(None, 1000.0), None);
}

/// The status that no longer tells a backup as running tells it as the plan's last one: a page
/// draws the plan when it sees the end, and would go on showing the backup before.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_backup_that_ends_is_the_last_one_in_the_same_status() {
    let dir = tempfile::tempdir().unwrap();
    let core = start(dir.path(), None, false).await;
    let socket = &core.socket;
    let location = dir.path().join("repos/disk");
    std::fs::create_dir_all(&location).unwrap();
    std::fs::create_dir_all(dir.path().join("data")).unwrap();
    std::fs::write(dir.path().join("data/a.txt"), "a").unwrap();
    let storage = json!({"name": "Disk", "kind": "local", "location": location.to_string_lossy()});
    let (_, _, body) = call(socket, "POST", "/api/v1/storages", &[], &storage.to_string()).await;
    let storage = parsed(&body)["storage"]["id"].clone();
    let plan =
        json!({"name": "Data", "storage": storage, "path": "main", "paths": [dir.path().join("data").to_string_lossy()]});
    assert_eq!(call(socket, "POST", "/api/v1/plans", &[], &plan.to_string()).await.0, 201);
    let plan = core.parts.store.config().plans[0].id.clone();
    for _ in 0..8 {
        let (status, _, body) = call(socket, "POST", &format!("/api/v1/plans/{plan}/run"), &[], "").await;
        assert_eq!(status, 202, "{}", parsed(&body));
        let id = parsed(&body)["id"].clone();
        // Many pages ask at once, without a pause, until it is over.
        let asking = (0..12).map(|_| {
            let (socket, id) = (socket.clone(), id.clone());
            tokio::spawn(async move {
                loop {
                    let told = parsed(&call(&socket, "GET", "/api/v1/status", &[], "").await.2);
                    let running = told["operations"].as_array().unwrap().iter().any(|op| op["id"] == id);
                    if !running {
                        return told["plans"][0]["last"]["id"].clone();
                    }
                }
            })
        });
        for page in futures_util::future::join_all(asking).await {
            assert_eq!(page.unwrap(), id, "it ended, and the plan's last backup is another one");
        }
    }
}

/// A document read before something was changed elsewhere is refused, so that the change is not
/// undone without a word; one that does not say what it read is written over whatever is there.
#[tokio::test]
async fn what_changed_elsewhere_is_not_undone() {
    let dir = tempfile::tempdir().unwrap();
    let core = start(dir.path(), None, false).await;
    let socket = &core.socket;
    let location = dir.path().join("repos/disk");
    std::fs::create_dir_all(&location).unwrap();
    std::fs::create_dir_all(dir.path().join("data")).unwrap();
    std::fs::write(dir.path().join("data/a.txt"), "a").unwrap();
    let storage = json!({"name": "Disk", "kind": "local", "location": location.to_string_lossy()});
    let (status, _, body) = call(socket, "POST", "/api/v1/storages", &[], &storage.to_string()).await;
    assert_eq!(status, 201);
    let storage = parsed(&body)["storage"]["id"].clone();
    let plan =
        json!({"name": "Data", "storage": storage, "path": "main", "paths": [dir.path().join("data").to_string_lossy()]});
    assert_eq!(call(socket, "POST", "/api/v1/plans", &[], &plan.to_string()).await.0, 201);
    let read = async |path: &str| parsed(&call(socket, "GET", path, &[], "").await.2);
    // Each: where it is in the configuration, its address, and a field that is not what is asked.
    for (kind, field, asked, other) in [
        ("storages", "max_concurrent", json!(7), "name"),
        ("plans", "excludes", json!(["*.iso"]), "name"),
        ("settings", "max_concurrent", json!(5), "instance_name"),
    ] {
        let item = async || {
            let config = read("/api/v1/config").await;
            let item = &config[kind];
            if item.is_array() { item[0].clone() } else { item.clone() }
        };
        let before = item().await;
        let path = match before["id"].as_str() {
            Some(id) => format!("/api/v1/{kind}/{id}"),
            None => format!("/api/v1/{kind}"),
        };
        let revision = read("/api/v1/status").await["config_rev"].clone();
        assert!(
            revision.is_string() && revision == read("/api/v1/config").await["rev"],
            "{kind}"
        );
        let put = async |mut document: Value, change: (&str, Value)| {
            document[change.0] = change.1;
            let (status, _, body) = call(socket, "PUT", &path, &[], &document.to_string()).await;
            (status, parsed(&body)["error"].clone())
        };
        assert_eq!(put(before.clone(), (field, asked.clone())).await.0, 200, "{kind}");
        assert_ne!(read("/api/v1/status").await["config_rev"], revision, "{kind}");
        // The other page still has what it read before.
        assert_eq!(
            put(before.clone(), (other, json!("Renamed"))).await,
            (409, json!("changed_elsewhere")),
            "{kind}"
        );
        assert_eq!(item().await[field], asked, "{kind}");
        // Read again, it is changed, and both changes are there.
        assert_eq!(put(item().await, (other, json!("Renamed"))).await.0, 200, "{kind}");
        let after = item().await;
        assert_eq!((&after[field], &after[other]), (&asked, &json!("Renamed")), "{kind}");
        // A script that says what it wants, and not what it saw.
        let mut document = before.clone();
        document.as_object_mut().unwrap().remove("rev");
        assert_eq!(put(document, (other, json!("Script"))).await.0, 200, "{kind}");
        assert_eq!(item().await[field], before[field], "{kind}");
    }
}

/// A plan is late when the last run it had to make was not made, not for a time of the day it
/// had no run at: its schedule was changed after.
#[tokio::test]
async fn a_schedule_just_changed_is_not_late() {
    let dir = tempfile::tempdir().unwrap();
    let core = start(dir.path(), None, false).await;
    let socket = &core.socket;
    for folder in ["repos/disk", "data"] {
        std::fs::create_dir_all(dir.path().join(folder)).unwrap();
    }
    let storage = json!({"name": "Disk", "kind": "local", "location": dir.path().join("repos/disk").to_string_lossy()});
    let body = call(socket, "POST", "/api/v1/storages", &[], &storage.to_string()).await.2;
    let storage = parsed(&body)["storage"]["id"].clone();
    // Every day at the time it was hours ago.
    #[allow(clippy::cast_possible_truncation)]
    let now = crate::history::now() as i64;
    let daily = |hours: i64| crate::clock::local_text(now - hours * 3600, "%-M %-H * * *").unwrap();
    let mut plan = json!({"name": "Data", "storage": storage, "path": "main", "schedule": daily(7),
        "paths": [dir.path().join("data").to_string_lossy()]});
    let (status, _, body) = call(socket, "POST", "/api/v1/plans", &[], &plan.to_string()).await;
    assert_eq!(status, 201);
    let id = parsed(&body)["plan"]["id"].as_str().unwrap().to_string();
    // Its last backup ended six hours ago: the run of seven hours ago.
    #[allow(clippy::cast_precision_loss)]
    let ended = (now - 6 * 3600) as f64;
    let mut row = crate::history::OpRow {
        kind: "backup".into(),
        plan: Some(id.clone()),
        repo: Some(id.clone()),
        trigger: "schedule".into(),
        status: "queued".into(),
        queued: ended - 60.0,
        ..Default::default()
    };
    let op = core.parts.history.add(&row).unwrap();
    (row.status, row.ended) = ("success".into(), Some(ended));
    core.parts.history.update(op, &row, None).unwrap();
    let state = async || {
        let board = parsed(&call(socket, "GET", "/api/v1/dashboard?days=1", &[], "").await.2);
        board["plans"][0]["state"].as_str().unwrap().to_string()
    };
    assert_eq!(state().await, "ok");
    // Moved to the time it was four hours ago: today's has gone by, and was never one of its runs.
    plan["schedule"] = json!(daily(4));
    let path = format!("/api/v1/plans/{id}");
    assert_eq!(call(socket, "PUT", &path, &[], &plan.to_string()).await.0, 200);
    assert_eq!(state().await, "ok");
}

/// A plan is paused by an administrator alone, whatever else is wrong with it; and not one that
/// the configuration as code names.
#[tokio::test]
async fn pausing_is_for_administrators() {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("own.yaml");
    let core = start_with(dir.path(), None, false, Some(file.clone())).await;
    let mode = |path: &FsPath, mode| std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    let hook = dir.path().join("hooks/dump");
    std::fs::write(&hook, "#!/bin/sh\n").unwrap();
    mode(&hook, 0o755);
    mode(&dir.path().join("hooks"), 0o755);
    let disk = crate::store::tests::local_storage(&core.parts.store, dir.path(), "disk").await;
    let hooks = json!({"schedule": "0 3 * * *", "hooks": {"before": "dump"}});
    let plan = crate::store::tests::plan_on(&core.parts.store, dir.path(), &disk, "main", hooks).await;
    let ask = async |op: &str, role: &str| {
        let path = format!("/api/v1/plans/{}/{op}", plan.id);
        let (status, _, body) = call(&core.socket, "POST", &path, &[(HEADER_ROLES, role)], "").await;
        (status, parsed(&body))
    };
    let now = || core.parts.store.config().plan(&plan.id).unwrap().clone();
    for role in ["viewer", "operator", "restorer", "operator,restorer"] {
        let (status, body) = ask("pause", role).await;
        assert_eq!((status, &body["error"]), (403, &json!("role_forbidden")), "{role}");
    }
    assert_eq!(now(), plan);
    // One that could not be saved any more, its hook gone, is the one to pause.
    std::fs::remove_file(&hook).unwrap();
    let path = format!("/api/v1/plans/{}", plan.id);
    let paused = json!({"enabled": false, "name": "Data", "storage": disk, "path": "main", "paths": plan.paths, "hooks": {"before": "dump"}});
    assert_eq!(call(&core.socket, "PUT", &path, &[], &paused.to_string()).await.0, 400);
    assert_eq!(now(), plan);
    let (status, body) = ask("pause", "admin").await;
    assert_eq!((status, &body["changed"], &body["next"]), (200, &json!(true), &Value::Null));
    assert_eq!(
        now(),
        crate::config::Plan {
            enabled: false,
            ..plan.clone()
        },
        "nothing else of it"
    );
    let (status, body) = ask("resume", "admin").await;
    assert_eq!(
        (status, &body["changed"], &body["plan"]["enabled"]),
        (200, &json!(true), &json!(true))
    );
    assert!(body["next"].as_f64().unwrap() > crate::history::now());
    assert_eq!(now(), plan);
    let (status, body) = ask("resume", "admin").await;
    assert_eq!((status, &body["changed"]), (200, &json!(false)));
    let nobody = "/api/v1/plans/zzzz9999/pause";
    assert_eq!(call(&core.socket, "POST", nobody, &[], "").await.0, 404);

    let data = dir.path().join("data");
    let text = format!(
        "version: 1\nplans:\n  - name: Data\n    storage: disk\n    path: main\n    paths: [{}]\n",
        data.display()
    );
    std::fs::write(&file, text).unwrap();
    mode(&file, 0o600);
    core.parts.declared.run(&core.parts, "test").await;
    assert!(core.parts.declared.names("plans", "Data"), "{}", core.parts.declared.status());
    let (status, body) = ask("pause", "admin").await;
    assert_eq!((status, &body["error"]), (409, &json!("managed_by_file")));
    assert!(now().enabled);
}

/// The file that applies a configuration, or has one checked, is asked for on the commands'
/// socket only: not even an administrator of the page has a file of the machine read.
#[tokio::test]
async fn a_file_is_applied_for_commands_alone() {
    let dir = tempfile::tempdir().unwrap();
    let core = start(dir.path(), None, false).await;
    let secret = dir.path().join("secret");
    std::fs::write(&secret, "https://ntfy.example/x").unwrap();
    let body = json!({"file": "x", "document": {"version": 1, "settings": {"notify_url": {"file": secret}}}});
    for path in [DECLARED_APPLY_PATH, DECLARED_CHECK_PATH] {
        let (status, _, answer) = call(&core.socket, "POST", path, &[(HEADER_ROLES, "admin")], &body.to_string()).await;
        assert_eq!((status, &parsed(&answer)["error"]), (404, &json!("not_found")), "{path}");
    }
    assert_eq!(core.parts.store.vault().notify_url(), "");
}

/// One preview and one dry run at a time, in each core. Another core in the same process, as
/// that of a test beside this one, has turns of its own.
#[tokio::test]
async fn previews_and_dry_runs_take_turns() {
    let dirs = [tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap()];
    let mut asked = Vec::new();
    for dir in &dirs {
        let core = start(dir.path(), None, false).await;
        std::fs::write(dir.path().join("data/a.txt"), "hello").unwrap();
        let disk = crate::store::tests::local_storage(&core.parts.store, dir.path(), "disk").await;
        let plan = crate::store::tests::plan_on(&core.parts.store, dir.path(), &disk, "main", json!({})).await;
        assert_eq!(test_and_record(&core.parts, &plan.id, true).await["state"], "ok");
        let path = format!("/api/v1/plans/{}/run", plan.id);
        assert_eq!(call(&core.socket, "POST", &path, &[], "").await.0, 202);
        idle(&core).await;
        core.parts.turns.shorten(Duration::from_secs(3));
        std::fs::write(dir.path().join("scan-slow"), "").unwrap();
        std::fs::write(dir.path().join("preview-slow"), "").unwrap();
        let preview = json!({"snapshot": "latest", "paths": plan.paths, "into": "in_place", "existing": "replace"});
        asked.push((
            core,
            [
                (
                    "/api/v1/plans/dry-run".to_string(),
                    json!({"paths": plan.paths}).to_string(),
                    "dry_run_busy",
                ),
                (
                    format!("/api/v1/repos/{}/restore/preview", plan.id),
                    preview.to_string(),
                    "preview_busy",
                ),
            ],
        ));
    }
    let (one, other) = (&asked[0], &asked[1]);
    let each = one
        .1
        .iter()
        .zip(&other.1)
        .map(async |((path, body, busy), (theirs, their_body, _))| {
            let turns = &one.0.parts.turns;
            let turn = if *busy == "dry_run_busy" {
                &turns.dry_run
            } else {
                &turns.preview
            };
            let first = call(&one.0.socket, "POST", path, &[], body);
            let while_it_runs = async {
                turn.taken().await;
                let elsewhere = call(&other.0.socket, "POST", theirs, &[], their_body);
                tokio::join!(call(&one.0.socket, "POST", path, &[], body), elsewhere)
            };
            let (first, (second, elsewhere)) = tokio::join!(first, while_it_runs);
            assert_eq!((second.0, &parsed(&second.2)["error"]), (409, &json!(busy)));
            for (status, _, body) in [first, elsewhere] {
                assert_eq!(status, 200, "{path}: {}", String::from_utf8_lossy(&body));
            }
        });
    futures_util::future::join_all(each).await;
    // Their turns over, the next ones have them.
    for name in ["scan-slow", "preview-slow"] {
        std::fs::remove_file(dirs[0].path().join(name)).unwrap();
    }
    for (path, body, _) in &one.1 {
        assert_eq!(call(&one.0.socket, "POST", path, &[], body).await.0, 200, "{path}");
    }
}

/// What is taken out of a backup is in the audit log: who took it, from where, which snapshot and
/// which path. What only looks is not there, nor what was refused or not found.
#[tokio::test]
async fn a_download_is_in_the_audit_log() {
    let dir = tempfile::tempdir().unwrap();
    let core = start(dir.path(), None, false).await;
    let docs = dir.path().join("data/docs");
    std::fs::create_dir_all(&docs).unwrap();
    // A name that would show as another one: its end turned round.
    std::fs::write(docs.join("a \"b\"\u{202e}txt.exe"), "hello").unwrap();
    std::fs::write(docs.join("film"), vec![7; 4 * DOWNLOAD_CHUNK]).unwrap();
    std::fs::write(docs.join("empty"), "").unwrap();
    let docs = docs.display();
    let disk = crate::store::tests::local_storage(&core.parts.store, dir.path(), "disk").await;
    let plan = crate::store::tests::plan_on(&core.parts.store, dir.path(), &disk, "main", json!({})).await;
    assert_eq!(test_and_record(&core.parts, &plan.id, true).await["state"], "ok");
    let run = format!("/api/v1/plans/{}/run", plan.id);
    assert_eq!(call(&core.socket, "POST", &run, &[], "").await.0, 202);
    idle(&core).await;
    let ask = async |method: &str, what: &str, role: &str| {
        let who = [(HEADER_ROLES, role), (HEADER_USER, "anna"), (HEADER_CLIENT, "192.0.2.5")];
        call(&core.socket, method, &format!("/api/v1/repos/{}/{what}", plan.id), &who, "").await
    };
    let audited = || {
        let lines = core.parts.logs.since(0).into_iter();
        let taken = lines.filter(|l| l.source == SOURCE_AUDIT && l.text.starts_with("Download"));
        taken.map(|l| l.text).collect::<Vec<_>>()
    };
    let (_, _, body) = ask("GET", "snapshots", "restorer").await;
    let snapshot = parsed(&body)[0]["id"].as_str().unwrap().to_string();
    let file = format!("download?snapshot={snapshot}&path={docs}/a%20%22b%22%E2%80%AEtxt.exe");

    for (method, what, role, status) in [
        ("GET", format!("ls?snapshot={snapshot}&path={docs}"), "restorer", 200),
        ("GET", "find?pattern=empty".to_string(), "restorer", 200),
        ("HEAD", file.clone(), "restorer", 200),
        ("GET", file.clone(), "operator", 403),
        (
            "GET",
            format!("download?snapshot={snapshot}&path={docs}/none"),
            "restorer",
            502,
        ),
        ("GET", format!("{file}&archive=rar"), "restorer", 400),
    ] {
        assert_eq!(ask(method, &what, role).await.0, status, "{method} {what}");
    }
    assert_eq!(audited(), [""; 0]);

    let mut expected = Vec::new();
    let by = "by \"anna\" from \"192.0.2.5\"";
    let (status, _, body) = ask("GET", &file, "restorer").await;
    assert_eq!((status, body.as_slice()), (200, b"hello".as_slice()));
    let first = format!(
        "Download from snapshot {} of Data {by}: \"{docs}/a \\\"b\\\"\\u{{202e}}txt.exe\"",
        &snapshot[..8]
    );
    expected.push(first);
    assert_eq!(audited(), expected);
    let folder = format!("download?snapshot=latest&path={docs}&archive=zip");
    assert_eq!(ask("GET", &folder, "admin").await.0, 200);
    expected.push(format!("Download from the newest snapshot of Data {by}: \"{docs}\" as zip"));
    let empty = format!("download?snapshot=latest&path={docs}/empty");
    assert_eq!(ask("GET", &empty, "restorer").await.0, 200);
    expected.push(format!("Download from the newest snapshot of Data {by}: \"{docs}/empty\""));
    // One stopped halfway: what had gone by then was taken. Of one that fails before it begins nothing was.
    std::fs::write(dir.path().join("dump-breaks"), "").unwrap();
    assert_eq!(ask("GET", &file, "restorer").await.0, 502);
    let film = format!("download?snapshot=latest&path={docs}/film");
    assert_eq!(ask("GET", &film, "restorer").await.2, b"<broken>");
    expected.push(format!("Download from the newest snapshot of Data {by}: \"{docs}/film\""));
    assert_eq!(audited(), expected);
}

/// What a command may do besides its roles is what is listed, by method and by route: anything
/// else of an administrator's, there today or added tomorrow, is not.
#[test]
fn what_a_command_may_do() {
    let plan = "/api/v1/plans/{plan}";
    let may = |method: &str, template: &str, path: &str| command_may(&method.parse().unwrap(), template, path);
    for (method, template) in [
        ("POST", "/api/v1/plans"),
        ("PUT", plan),
        ("DELETE", plan),
        ("POST", "/api/v1/storages"),
        ("PUT", "/api/v1/storages/{storage}"),
        ("DELETE", "/api/v1/storages/{storage}"),
        ("POST", DECLARED_APPLY_PATH),
        ("POST", DECLARED_CHECK_PATH),
        ("POST", "/api/v1/plans/dry-run"),
        ("POST", "/api/v1/notify/test"),
        ("PUT", "/api/v1/settings"),
        ("POST", "/api/v1/recovery-kit/saved"),
        ("POST", "/api/v1/storages/{storage}/repository"),
        ("POST", "/api/v1/operations/remove"),
        ("POST", "/api/v1/update/check"),
    ] {
        assert!(may(method, template, template), "{method} {template}");
        assert!(
            !may("PATCH", template, template) && !may("GET", template, template),
            "{template}"
        );
    }
    let folders = "/api/v1/storages/{storage}/folders";
    assert!(may("GET", folders, folders) && !may("POST", folders, folders));
    let containers = "/api/v1/containers";
    assert!(may("GET", containers, containers) && !may("POST", containers, containers));
    let copies = "/api/v1/state/copies";
    assert!(may("GET", copies, copies) && may("POST", copies, copies) && !may("DELETE", copies, copies));
    let operation = "/api/v1/plans/{plan}/{op}";
    for (last, allowed) in [
        ("pause", true),
        ("resume", true),
        ("command", true),
        ("run", false),
        ("anything", false),
    ] {
        assert_eq!(
            may("POST", operation, &format!("/api/v1/plans/abcd1234/{last}")),
            allowed,
            "{last}"
        );
    }
    for (method, template) in [
        ("POST", "/api/v1/plans/{plan}/command/write"),
        ("POST", "/api/v1/settings"),
        ("POST", "/api/v1/state/copies/{name}/restore"),
        ("DELETE", "/api/v1/state/copies/{name}"),
        ("POST", "/api/v1/state/export"),
        ("POST", "/api/v1/update/install"),
        ("POST", "/api/v1/host-keys"),
        ("POST", "/api/v1/recovery-kit"),
        ("GET", "/api/v1/browse"),
        ("POST", "/api/v1/key"),
        ("POST", "/api/v1/state/import"),
        ("PUT", "/api/v1/plans"),
        ("POST", plan),
        ("", ""),
    ] {
        let method = if method.is_empty() { "POST" } else { method };
        assert!(!may(method, template, template), "{method} {template}");
    }
}

/// The containers of the machine are told to an administrator alone, with who backs up what; a
/// plan that names one that is no name is refused with the field it is in.
#[tokio::test]
async fn containers_are_told() {
    use crate::containers::Sockets;
    use crate::containers::daemon::tests::Fake;
    use crate::containers::tests::{id, told};
    let dir = tempfile::tempdir().unwrap();
    let core = start(dir.path(), None, false).await;
    let data = dir.path().join("data").to_string_lossy().into_owned();
    let list = json!([
        told(
            'a',
            "app",
            "nginx:alpine",
            "cloud",
            &[("volume", "html", &data, "/html", true)]
        ),
        told('b', "db", "postgres:17", "cloud", &[]),
    ]);
    let fake = Fake::start(dir.path(), "docker.sock", list);
    fake.set(|answers| {
        let given = json!({"Config": {"Env": ["POSTGRES_USER=cloud", "POSTGRES_PASSWORD=never-told"]}});
        answers.whole.insert(id('b'), given);
    });
    core.parts.store.set_sockets(Sockets::of(&[("docker", &fake.socket)]));
    let get = async |role: &str| {
        let (status, _, body) = call(&core.socket, "GET", "/api/v1/containers", &[(HEADER_ROLES, role)], "").await;
        (status, serde_json::from_slice::<Value>(&body).unwrap())
    };
    for role in ["viewer", "operator", "restorer", "operator,restorer"] {
        assert_eq!(get(role).await.0, 403, "{role}");
    }
    assert!(fake.paths().is_empty(), "nobody was asked for them");
    let disk = crate::store::tests::local_storage(&core.parts.store, dir.path(), "disk").await;
    let plan = json!({"name": "Cloud", "storage": disk, "path": "cloud", "paths": [data], "containers": ["docker:cloud/*"]});
    let (status, _, body) = call(&core.socket, "POST", "/api/v1/plans", &[], &plan.to_string()).await;
    assert_eq!(status, 201);
    let plan_id = parsed(&body)["plan"]["id"].as_str().unwrap().to_string();
    assert_eq!(parsed(&body)["plan"]["containers"], json!(["docker:cloud/*"]));
    let (status, told) = get("admin").await;
    assert_eq!(status, 200);
    assert_eq!(
        told["runtimes"],
        json!({"docker": {"state": "ok", "text": ""}, "podman": {"state": "unset", "text": "root wants it not asked"}})
    );
    assert_eq!(
        told["containers"][0],
        json!({
            "runtime": "docker", "name": "app", "image": "nginx:alpine", "state": "running", "project": "cloud", "database": null,
            "folders": [{"path": data, "filesystem": told["containers"][0]["folders"][0]["filesystem"], "volume": "html",
                "inside": "/html", "holds": "data", "writes": true, "problem": "", "plans": [plan_id]}],
        })
    );
    assert_eq!(told["leads"], json!({}));
    assert_eq!(
        told["containers"][1]["database"],
        json!({"kind": "postgresql", "user": "cloud", "password": "", "plans": []})
    );
    let gap = json!([{"container": "docker:db", "code": "dump", "what": "postgresql"}]);
    assert_eq!(told["uncovered"], json!({plan_id: gap}));
    assert!(!told.to_string().contains("never-told"));
    let mut wrong = plan;
    wrong["containers"] = json!(["cloud"]);
    let (status, _, body) = call(&core.socket, "POST", "/api/v1/plans", &[], &wrong.to_string()).await;
    let problem = parsed(&body)["problems"][0].clone();
    assert_eq!(
        (status, &problem["field"], &problem["code"]),
        (400, &json!("containers"), &json!("container_invalid"))
    );
}

/// A person signs in to the service of a storage from the page: the token is taken by the storage when it is
/// saved, and is never told; and signs in again to one that is there, with the secret it has.
#[tokio::test]
async fn somebody_signs_in_to_a_storage() {
    use crate::signin::tests::back_with;
    let dir = tempfile::tempdir().unwrap();
    let core = start(dir.path(), None, false).await;
    let socket = core.socket.as_path();
    let begin = "/api/v1/storages/sign-in";
    let mut drive = json!({"name": "Drive", "kind": "rclone", "rclone_type": "drive",
        "options": {"client_id": "me", "scope": "drive.file"}, "secrets": {"client_secret": "s3cret"}});
    // As a storage that is saved: what is wrong is told of its field. And only where the page can.
    let mut wrong = drive.clone();
    wrong["options"]["config_dir"] = json!("/etc");
    let (status, _, body) = call(socket, "POST", begin, &[], &wrong.to_string()).await;
    assert_eq!(
        (status, parsed(&body)["problems"][0]["field"].clone()),
        (400, json!("options.config_dir"))
    );
    let other = json!({"name": "S", "kind": "rclone", "rclone_type": "sftp", "options": {"host": "nas.lan"}});
    let (status, _, body) = call(socket, "POST", begin, &[], &other.to_string()).await;
    assert_eq!((status, parsed(&body)["error"].clone()), (400, json!("sign_in_elsewhere")));
    let mut busy = drive.clone();
    busy["options"]["client_id"] = json!("busy");
    let (status, _, body) = call(socket, "POST", begin, &[], &busy.to_string()).await;
    assert_eq!((status, parsed(&body)["error"].clone()), (502, json!("sign_in_busy")));

    let (status, _, body) = call(socket, "POST", begin, &[], &drive.to_string()).await;
    let one = parsed(&body);
    assert_eq!(status, 200, "{one}");
    let mine = format!("{begin}/{}", one["id"].as_str().unwrap());
    let (address, back) = (one["address"].as_str().unwrap(), one["back"].as_str().unwrap());
    assert!(!one.to_string().contains("s3cret"));
    let look = async || parsed(&call(socket, "GET", &mine, &[], "").await.2);
    assert_eq!(look().await, json!({"state": "waiting"}));
    // Not saved before it is done, nor with one that is not there.
    for (id, code) in [(one["id"].clone(), "sign_in_waiting"), (json!("another"), "sign_in_over")] {
        drive["sign_in"] = id;
        let (status, _, body) = call(socket, "POST", "/api/v1/storages", &[], &drive.to_string()).await;
        let problem = &parsed(&body)["problems"][0];
        assert_eq!(
            (status, &problem["field"], &problem["code"]),
            (400, &json!("sign_in"), &json!(code))
        );
    }
    let answer = |address: &str| json!({"address": address}).to_string();
    let (status, _, body) = call(socket, "POST", &mine, &[], &answer("http://127.0.0.1/")).await;
    let problem = &parsed(&body)["problems"][0];
    assert_eq!(
        (status, &problem["code"], &problem["params"]["back"]),
        (400, &json!("sign_in_address"), &json!(back))
    );
    let (status, _, body) = call(socket, "POST", &mine, &[], &answer(&back_with(address, back, "code=abc"))).await;
    assert_eq!((status, parsed(&body)), (200, json!({"state": "done"})));
    assert_eq!(look().await, json!({"state": "done"}));
    // With another client the token would be of no use.
    drive["sign_in"] = one["id"].clone();
    let mut changed = drive.clone();
    changed["options"]["client_id"] = json!("other");
    let (status, _, body) = call(socket, "POST", "/api/v1/storages", &[], &changed.to_string()).await;
    assert_eq!(
        (status, parsed(&body)["problems"][0]["code"].clone()),
        (400, json!("sign_in_changed"))
    );
    // Refused for something else, it can be sent again.
    let mut nameless = drive.clone();
    nameless["name"] = json!("");
    assert_eq!(
        call(socket, "POST", "/api/v1/storages", &[], &nameless.to_string()).await.0,
        400
    );
    let (status, _, body) = call(socket, "POST", "/api/v1/storages", &[], &drive.to_string()).await;
    let saved = parsed(&body);
    assert_eq!(status, 201, "{saved}");
    assert_eq!(saved["storage"]["secret_names"], json!(["client_secret", "token"]));
    assert!(!saved.to_string().contains("at-abc") && saved["storage"].get("sign_in").is_none());
    let conf = || std::fs::read_to_string(&core.parts.store.rclone.conf).unwrap();
    assert!(conf().contains("at-abc") && conf().contains("rt-me"), "{}", conf());
    // Taken once.
    assert_eq!(call(socket, "GET", &mine, &[], "").await.0, 404);
    let logged = |words: &str| core.parts.logs.since(0).iter().any(|line| line.text.contains(words));
    assert!(logged("Drive: somebody signed in to its service"));
    assert!(!logged("abc") && !logged("s3cret"));

    // Again, to the one that is there: its secret is not typed.
    let id = saved["storage"]["id"].as_str().unwrap();
    drive["secrets"] = json!({"client_secret": null, "token": null});
    drive.as_object_mut().unwrap().remove("sign_in");
    let mut asked = drive.clone();
    asked["storage"] = json!(id);
    let one = parsed(&call(socket, "POST", begin, &[], &asked.to_string()).await.2);
    let mine = format!("{begin}/{}", one["id"].as_str().unwrap());
    let there = back_with(one["address"].as_str().unwrap(), one["back"].as_str().unwrap(), "code=second");
    assert_eq!(
        parsed(&call(socket, "POST", &mine, &[], &answer(&there)).await.2)["state"],
        "done"
    );
    drive["sign_in"] = one["id"].clone();
    let place = format!("/api/v1/storages/{id}");
    assert_eq!(call(socket, "PUT", &place, &[], &drive.to_string()).await.0, 200);
    assert!(conf().contains("at-second") && !conf().contains("at-abc"), "{}", conf());
    // Given up.
    let one = parsed(&call(socket, "POST", begin, &[], &asked.to_string()).await.2);
    let mine = format!("{begin}/{}", one["id"].as_str().unwrap());
    assert_eq!(call(socket, "DELETE", &mine, &[], "").await.0, 200);
    let (status, _, body) = call(socket, "POST", &mine, &[], &answer(&there)).await;
    assert_eq!((status, parsed(&body)["error"].clone()), (404, json!("sign_in_over")));
    // What a service sets beside the token is an option of the storage.
    let mut cloud = json!({"name": "Cloud", "kind": "rclone", "rclone_type": "pcloud", "options": {}});
    let one = parsed(&call(socket, "POST", begin, &[], &cloud.to_string()).await.2);
    let mine_too = format!("{begin}/{}", one["id"].as_str().unwrap());
    let there = back_with(one["address"].as_str().unwrap(), one["back"].as_str().unwrap(), "code=1");
    assert_eq!(
        parsed(&call(socket, "POST", &mine_too, &[], &answer(&there)).await.2)["state"],
        "done"
    );
    cloud["sign_in"] = one["id"].clone();
    let saved = parsed(&call(socket, "POST", "/api/v1/storages", &[], &cloud.to_string()).await.2);
    assert_eq!(saved["storage"]["options"], json!({"hostname": "eapi.pcloud.com"}), "{saved}");
    // For who manages the storages alone.
    let viewer = [("x-quickrest-roles", "viewer,operator,restorer")];
    for method in ["GET", "POST", "DELETE"] {
        assert_eq!(call(socket, method, &mine, &viewer, "{}").await.0, 403, "{method}");
    }
    assert_eq!(call(socket, "POST", begin, &viewer, &asked.to_string()).await.0, 403);
}

/// A storage on OneDrive is saved with the drive and the folder that were found as somebody signed in; and why they were
/// not is told, and written in the log, without the token.
#[tokio::test]
async fn a_storage_on_onedrive_knows_its_place() {
    use crate::onedrive::tests::{folder, made_up_graph};
    use crate::signin::tests::back_with;
    let dir = tempfile::tempdir().unwrap();
    let core = start(dir.path(), None, false).await;
    let socket = core.socket.as_path();
    let begin = "/api/v1/storages/sign-in";
    let denied = json!({"error": {"code": "accessDenied", "message": "Access denied"}});
    // It is asked three times before it is a no.
    let no = || (403, denied.clone());
    let (graph, _) = made_up_graph(vec![no(), no(), no(), (200, folder("F!1", "D1", "business"))]).await;
    let mut cloud = json!({"name": "Cloud", "kind": "rclone", "rclone_type": "onedrive",
        "options": {"access_scopes": crate::onedrive::OWN_FOLDER, "tenant_url": graph}});
    let sign_in = async |document: &Value| {
        let one = parsed(&call(socket, "POST", begin, &[], &document.to_string()).await.2);
        let (address, back) = (one["address"].as_str().unwrap(), one["back"].as_str().unwrap());
        assert!(back.starts_with("http://localhost:"), "{one}");
        let answer = json!({"address": back_with(address, back, "code=abc")}).to_string();
        let path = format!("{begin}/{}", one["id"].as_str().unwrap());
        (one["id"].clone(), call(socket, "POST", &path, &[], &answer).await.2)
    };
    let (_, told) = sign_in(&cloud).await;
    let why = "127.0.0.1: HTTP 403 Access denied";
    assert_eq!(
        parsed(&told),
        json!({"state": "failed", "code": "onedrive_no_folder", "params": {"text": why}})
    );
    let logged = |words: &str| core.parts.logs.since(0).iter().any(|line| line.text.contains(words));
    assert!(logged(&format!("a sign-in failed: onedrive_no_folder {why}")) && !logged("at-abc"));

    let (id, told) = sign_in(&cloud).await;
    assert_eq!(parsed(&told), json!({"state": "done"}));
    cloud["sign_in"] = id;
    let saved = parsed(&call(socket, "POST", "/api/v1/storages", &[], &cloud.to_string()).await.2);
    let place = json!({"access_scopes": crate::onedrive::OWN_FOLDER, "drive_id": "D1", "drive_type": "business",
        "root_folder_id": "F!1", "tenant_url": graph});
    assert_eq!(saved["storage"]["options"], place, "{saved}");
    assert_eq!(saved["storage"]["secret_names"], json!(["token"]));
    let conf = std::fs::read_to_string(&core.parts.store.rclone.conf).unwrap();
    assert!(conf.contains("at-abc") && conf.contains("root_folder_id = F!1"), "{conf}");
}

/// A file or a folder of a snapshot is prepared on this machine, and then downloaded, whole or from where a
/// download broke off, as many times as one likes; it goes when somebody says so, and in its time.
#[tokio::test]
async fn files_are_prepared_for_download() {
    let dir = tempfile::tempdir().unwrap();
    let core = start(dir.path(), None, false).await;
    let socket = core.socket.as_path();
    let disk = crate::store::tests::local_storage(&core.parts.store, dir.path(), "disk").await;
    let data = dir.path().join("data").to_string_lossy().into_owned();
    std::fs::write(format!("{data}/a.txt"), "0123456789").unwrap();
    let document = json!({"name": "Docs", "storage": disk, "path": "docs", "paths": [data]}).to_string();
    let (_, _, body) = call(socket, "POST", "/api/v1/plans", &[], &document).await;
    let id = parsed(&body)["plan"]["id"].as_str().unwrap().to_string();
    idle(&core).await;
    call(socket, "POST", &format!("/api/v1/plans/{id}/run"), &[], "").await;
    idle(&core).await;
    let place = format!("/api/v1/repos/{id}/archives");
    let anna = [
        ("x-quickrest-user", "anna"),
        ("x-quickrest-client", "192.0.2.20"),
        ("x-quickrest-roles", "restorer"),
    ];
    let prepare = async |path: &str, archive: &str| {
        let asked = json!({"snapshot": "latest", "path": path, "archive": archive}).to_string();
        let (status, _, body) = call(socket, "POST", &place, &anna, &asked).await;
        let op = parsed(&body);
        assert_eq!((status, &op["kind"]), (202, &json!("archive")), "{op}");
        idle(&core).await;
        let (_, _, body) = call(socket, "GET", &format!("/api/v1/operations/{}", op["id"]), &[], "").await;
        parsed(&body)
    };
    let list = async || parsed(&call(socket, "GET", &place, &anna, "").await.2)["archives"].clone();
    let revision = async || parsed(&call(socket, "GET", "/api/v1/status", &[], "").await.2)["archives"].clone();
    let none = revision().await;
    assert_eq!((list().await, none.is_u64()), (json!([]), true));

    let done = prepare(&format!("{data}/a.txt"), "").await;
    assert_eq!(
        (&done["status"], &done["summary"]["size"], &done["summary"]["notify"]),
        (&json!("success"), &json!(10), &Value::Null),
        "{done}"
    );
    let ready = list().await[0].clone();
    assert_eq!(done["summary"]["ready"], ready["id"]);
    // Where they are is told with the space of its disk, as the other folders of QuickRest are.
    let system = parsed(&call(socket, "GET", "/api/v1/system", &[], "").await.2);
    let folder = core.parts.engine.archives().unwrap().folder().to_string_lossy().into_owned();
    let folders = system["disks"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|disk| disk["folders"].as_array().unwrap());
    let told: Vec<&Value> = folders.filter(|one| one["use"] == "downloads").collect();
    assert_eq!(told, [&json!({"use": "downloads", "path": folder})], "{system}");
    // The newest one when it was asked for: another may be the newest by the time that it is downloaded.
    let (_, _, body) = call(socket, "GET", &format!("/api/v1/repos/{id}/snapshots"), &[], "").await;
    let newest = parsed(&body)[0]["id"].clone();
    assert!(newest.is_string());
    assert_eq!(ready["snapshot"], newest);
    assert_eq!(
        (&ready["name"], &ready["size"], &ready["by"]),
        (&json!("a.txt"), &json!(10), &json!("anna"))
    );
    assert_eq!(
        ready["ends"].as_f64().unwrap() - ready["made"].as_f64().unwrap(),
        24.0 * 3600.0
    );
    assert_eq!(revision().await.as_u64(), none.as_u64().map(|before| before + 1));
    let file = format!("{place}/{}", ready["id"].as_str().unwrap());
    let get = async |more: &[(&str, &str)]| {
        let headers = [&anna[..], more].concat();
        call(socket, "GET", &file, &headers, "").await
    };
    let (status, headers, body) = get(&[]).await;
    assert_eq!((status, body.as_slice()), (200, b"0123456789".as_slice()));
    let told = |headers: &HeaderMap, name: &str| headers.get(name).map(|value| value.to_str().unwrap().to_string());
    assert_eq!(told(&headers, "content-length").as_deref(), Some("10"));
    assert_eq!(told(&headers, "accept-ranges").as_deref(), Some("bytes"));
    assert!(told(&headers, "content-disposition").unwrap().contains("filename=\"a.txt\""));
    let tag = told(&headers, "etag").unwrap();
    // From where it broke off, of the same file; of another one, all of it.
    let (status, headers, body) = get(&[("range", "bytes=4-"), ("if-range", &tag)]).await;
    assert_eq!((status, body.as_slice()), (206, b"456789".as_slice()));
    assert_eq!(told(&headers, "content-range").as_deref(), Some("bytes 4-9/10"));
    assert_eq!(told(&headers, "content-length").as_deref(), Some("6"));
    // From another address too, as of a phone that changes network halfway.
    let moved = [anna[0], ("x-quickrest-client", "192.0.2.21"), anna[2], ("range", "bytes=4-")];
    assert_eq!(call(socket, "GET", &file, &moved, "").await.0, 206);
    let (status, _, body) = get(&[("range", "bytes=4-"), ("if-range", "\"another\"")]).await;
    assert_eq!((status, body.len()), (200, 10));
    let (status, headers, _) = get(&[("range", "bytes=10-")]).await;
    assert_eq!(
        (status, told(&headers, "content-range").as_deref()),
        (416, Some("bytes */10"))
    );
    let (status, headers, body) = call(socket, "HEAD", &file, &anna, "").await;
    assert_eq!(
        (status, body.len(), told(&headers, "content-length").as_deref()),
        (200, 0, Some("10"))
    );

    // A folder as an archive, and never as if it were a file; nor a file as an archive.
    let done = prepare(&data, "zip").await;
    assert_eq!(done["status"], "success", "{done}");
    let zip = list().await[0].clone();
    assert_eq!((&zip["name"], &zip["archive"]), (&json!("data.zip"), &json!("zip")));
    for (path, archive, code) in [
        (data.clone(), "", "archive_invalid"),
        (format!("{data}/a.txt"), "tar", "archive_invalid"),
        (format!("{data}/none"), "", "path_missing"),
    ] {
        let failed = prepare(&path, archive).await;
        assert_eq!(
            (&failed["status"], &failed["error_code"]),
            (&json!("failed"), &json!(code)),
            "{failed}"
        );
    }
    assert_eq!(list().await.as_array().unwrap().len(), 2);
    for wrong in [
        json!({"snapshot": "latest", "path": data, "archive": "rar"}),
        json!({"snapshot": "latest", "path": data, "archive": "zip", "notify": "yes"}),
    ] {
        assert_eq!(
            call(socket, "POST", &place, &anna, &wrong.to_string()).await.0,
            400,
            "{wrong}"
        );
    }
    // One that is to be notified once it is ready says so in its summary, where the notifications look.
    let asked = json!({"snapshot": "latest", "path": format!("{data}/none"), "notify": true}).to_string();
    let op = parsed(&call(socket, "POST", &place, &anna, &asked).await.2);
    idle(&core).await;
    let (_, _, body) = call(socket, "GET", &format!("/api/v1/operations/{}", op["id"]), &[], "").await;
    assert_eq!(parsed(&body)["summary"]["notify"], true);

    // For who may take files out of the backups alone, and in the repository that it is of.
    let viewer = [("x-quickrest-roles", "viewer,operator")];
    for (method, at) in [("GET", &place), ("POST", &place), ("GET", &file), ("DELETE", &file)] {
        assert_eq!(call(socket, method, at, &viewer, "{}").await.0, 403, "{method} {at}");
    }
    let other = json!({"name": "Other", "storage": disk, "path": "other", "paths": [data]}).to_string();
    let other = parsed(&call(socket, "POST", "/api/v1/plans", &[], &other).await.2)["plan"]["id"].clone();
    let elsewhere = file.replace(&id, other.as_str().unwrap());
    for method in ["GET", "DELETE"] {
        assert_eq!(call(socket, method, &elsewhere, &anna, "").await.0, 404);
    }

    // All of them together, for the dashboard: for who may restore, and not for a token kept to some plans.
    let every = async |headers: &[(&str, &str)]| call(socket, "GET", "/api/v1/archives", headers, "").await;
    let (status, _, body) = every(&anna).await;
    let all = parsed(&body);
    assert_eq!(
        (status, all["hours"].clone(), all["archives"].clone()),
        (200, json!(24), list().await)
    );
    assert_eq!(all["archives"].as_array().unwrap().len(), 2);
    assert_eq!(every(&[("x-quickrest-roles", "viewer,operator")]).await.0, 403);
    let kept = [("x-quickrest-roles", "restorer"), ("x-quickrest-plans", id.as_str())];
    assert_eq!(every(&kept).await.0, 403);

    // Each is in the audit: asked for, taken (once, however many times it went on), deleted.
    assert_eq!(call(socket, "DELETE", &file, &anna, "").await.0, 200);
    let (status, _, body) = get(&[]).await;
    assert_eq!((status, parsed(&body)["error"].clone()), (404, json!("archive_gone")));
    assert_eq!(call(socket, "DELETE", &file, &anna, "").await.0, 404);
    let lines: Vec<String> = core.parts.logs.since(0).into_iter().map(|line| line.text).collect();
    let count = |begins: &str| {
        let ends = format!("by \"anna\" from \"192.0.2.20\": \"{data}/a.txt\"");
        lines
            .iter()
            .filter(|line| line.starts_with(begins) && line.ends_with(&ends))
            .count()
    };
    assert_eq!(
        count("File prepared for download from the newest snapshot of Docs "),
        1,
        "{lines:#?}"
    );
    // Once: what went on from the middle has no line, and one that is the same is told with it (AuditLog).
    assert_eq!(count("Download of a file prepared from "), 1, "{lines:#?}");
    assert!(!lines.iter().any(|line| line.contains("192.0.2.21")), "{lines:#?}");
    assert_eq!(count("Deleted, a file prepared for download from "), 1, "{lines:#?}");

    // The other one goes by itself, by the hours of the settings.
    let settings = json!({"max_concurrent": 2, "archive_hours": 2}).to_string();
    assert_eq!(call(socket, "PUT", "/api/v1/settings", &[], &settings).await.0, 200);
    let made = zip["made"].as_f64().unwrap();
    core.parts.engine.expire_archives(made + 2.0 * 3600.0 - 1.0).await;
    assert_eq!(list().await.as_array().unwrap().len(), 1);
    // A moment after: a time that went through JSON may come back a hair earlier than it was.
    core.parts.engine.expire_archives(made + 2.0 * 3600.0 + 1.0).await;
    assert_eq!(list().await, json!([]));
    let gone = |line: &crate::procs::LogLine| line.text.contains("is deleted: its time was over");
    assert!(core.parts.logs.since(0).iter().any(gone));
    for hours in [0, 169] {
        let settings = json!({"max_concurrent": 2, "archive_hours": hours}).to_string();
        assert_eq!(call(socket, "PUT", "/api/v1/settings", &[], &settings).await.0, 400);
    }
}

/// Shares that are mounted, and whose server is off: whoever looks into one waits for ever, as nobody does here (the
/// test fails then, at the end of Silence). The page opens, what is elsewhere goes on, and who asks for what is there
/// is told which folder does not answer.
#[tokio::test]
async fn a_page_with_shares_that_do_not_answer() {
    let dir = tempfile::tempdir().unwrap();
    let top = std::fs::canonicalize(dir.path()).unwrap();
    let at = |name: &str| top.join(name).to_string_lossy().into_owned();
    for name in [
        "data/docs",
        "nas/photos",
        "nas/restores",
        "nas/backups",
        "restore",
        "repos",
        "hooks",
    ] {
        std::fs::create_dir_all(at(name)).unwrap();
    }
    std::fs::write(at("data/docs/a.txt"), "hello").unwrap();
    std::fs::write(at("nas/photos/b.jpg"), "there").unwrap();
    // One is reached over a link: that it leads to a share is known without a look at where it leads.
    std::os::unix::fs::symlink(at("nas/photos"), at("photos")).unwrap();
    let store = store_with(
        &top,
        Roots {
            backup: vec![at("photos"), at("nas/photos"), at("data")],
            restore: vec![at("restore")],
            inplace: vec![at("nas/restores"), at("data")],
            repo: vec![at("nas/backups"), at("repos")],
        },
    );
    let core = start_on(store, &top, None, false, None).await;
    let share = |name: &str| format!("2 1 0:40 / {} rw - nfs4 nas.lan:/x rw\n", at(name));
    let mounted = ["nas", "downloads", "staging", "data/far"].map(share).concat();
    let mounted = format!("1 0 8:1 / / rw - ext4 /dev/x rw\n{mounted}");
    std::fs::write(crate::disks::tests::paths_in(&top).mountinfo, mounted).unwrap();
    let (socket, store) = (&core.socket, &core.parts.store);
    let near = local_storage(store, &top, "near").await;
    let far = json!({"name": "Far", "kind": "local", "location": at("nas/backups")});
    let far = store.save_storage(None, &far).await.unwrap().id;
    let docs = json!({"paths": [at("data/docs")]});
    let (here, there) = (
        plan_on(store, &top, &near, "docs", docs.clone()).await.id,
        plan_on(store, &top, &far, "docs", docs).await.id,
    );
    let silent = ["nas", "downloads", "staging", "data/far", "outside"].map(|name| top.join(name));
    let silence = silent.map(|folder| crate::alive::tests::Silence::of(&folder));
    let ask = async |method: &str, path: &str, body: Value| {
        let body = if body.is_null() { String::new() } else { body.to_string() };
        let answered = call(socket, method, path, &[("x-quickrest-reauth", "1")], &body);
        let answered = tokio::time::timeout(Duration::from_secs(10), answered).await;
        let (status, _, body) = answered.unwrap_or_else(|_| panic!("{method} {path} answers"));
        (status, parsed(&body))
    };
    let encoded = |name: &str| utf8_percent_encode(&at(name), NON_ALPHANUMERIC).to_string();

    // The page opens: a folder on a share is there as far as anybody knows.
    let (status, config) = ask("GET", "/api/v1/config", Value::Null).await;
    assert_eq!((status, &config["roots"]["absent"]), (200, &json!([])));
    assert_eq!(config["staging"], json!({"path": at("staging"), "free": null, "total": null}));
    assert_eq!(ask("GET", "/api/v1/status", Value::Null).await.0, 200);
    let (status, folders) = ask("GET", "/api/v1/browse?path=", Value::Null).await;
    assert_eq!(
        (status, &folders["folders"]),
        (200, &json!([at("photos"), at("nas/photos"), at("data")]))
    );
    let (status, board) = ask("GET", "/api/v1/dashboard", Value::Null).await;
    let space: Vec<&String> = board["space"].as_object().unwrap().keys().collect();
    assert_eq!((status, space), (200, vec![&near]), "nobody can tell the room of the other");
    let (status, system) = ask("GET", "/api/v1/system", Value::Null).await;
    let disks = system["disks"].as_array().unwrap().iter();
    let silent: Vec<&Value> = disks.filter(|disk| disk["silent"] == true).collect();
    let told = |(of, name): (&str, &str)| {
        let folder = json!({"use": of, "path": at(name)});
        json!({"folders": [folder], "total": null, "free": null, "silent": true})
    };
    let all = [("staging", "staging"), ("downloads", "downloads"), ("repo", "nas/backups")].map(told);
    assert_eq!((status, silent), (200, all.iter().collect()));
    let (status, same) = ask("POST", "/api/v1/plans/same-disk", json!({"paths": [at("photos")]})).await;
    assert_eq!((status, &same["storages"][&far]["same"]), (200, &json!("server")));

    // A storage on a disk of this machine is tested, and one more is saved: the other folder that one may be in, which
    // comes first, has nothing to do with it.
    let (_, tested) = ask("POST", &format!("/api/v1/storages/{near}/test"), Value::Null).await;
    assert_eq!(tested["state"], "ok", "{tested}");
    let more = json!({"name": "More", "kind": "local", "location": at("repos/more")});
    let (status, saved) = ask("POST", "/api/v1/storages", more).await;
    assert_eq!((status, &saved["tested"]["code"]), (201, &json!("storage_new")), "{saved}");

    // Who asks for what is there is told which folder does not answer.
    let repo = format!("/api/v1/repos/{there}");
    let whole = json!({"snapshot": "latest", "paths": [at("data/docs")]});
    let into = |more: Value| {
        let mut asked = whole.clone();
        asked.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        asked
    };
    let of = format!("/api/v1/repos/{here}");
    for (method, path, body, folder) in [
        (
            "GET",
            format!("/api/v1/browse?path={}", encoded("nas/photos")),
            Value::Null,
            "nas/photos",
        ),
        (
            "GET",
            format!("/api/v1/browse?path={}", encoded("photos")),
            Value::Null,
            "photos",
        ),
        (
            "GET",
            format!("/api/v1/restore/folders?path={}", encoded("nas/restores")),
            Value::Null,
            "nas/restores",
        ),
        ("GET", format!("/api/v1/storages/{far}/folders"), Value::Null, "nas/backups"),
        ("GET", format!("{repo}/snapshots"), Value::Null, "nas/backups/docs"),
        ("GET", format!("{of}/archives/abcdefghijkl"), Value::Null, "downloads"),
        ("DELETE", format!("{of}/archives/abcdefghijkl"), Value::Null, "downloads"),
        (
            "GET",
            format!("{repo}/ls?snapshot=latest&path=%2F"),
            Value::Null,
            "nas/backups/docs",
        ),
        (
            "POST",
            format!("/api/v1/storages/{far}/repository"),
            json!({"path": "old", "password": "a-key-that-is-long"}),
            "nas/backups/old",
        ),
        (
            "POST",
            format!("{of}/restore"),
            into(json!({"into": "folder", "folder": at("nas/restores")})),
            "nas/restores",
        ),
        (
            "POST",
            format!("{of}/restore/preview"),
            into(json!({"into": "folder", "folder": at("nas/restores")})),
            "nas/restores",
        ),
    ] {
        let (status, told) = ask(method, &path, body).await;
        assert_eq!((status, &told["error"]), (409, &json!("folder_silent")), "{path}: {told}");
        assert_eq!(told["problems"][0]["params"]["text"], at(folder), "{path}");
    }
    // What is outside the folders that root allows is refused as ever, and not even asked.
    let elsewhere = |place: &str| into(json!({"into": place, "folder": at("outside"), "root": at("outside"), "name": "x"}));
    for (method, path, body, code) in [
        (
            "GET",
            format!("/api/v1/browse?path={}", encoded("outside")),
            Value::Null,
            "path_outside_roots",
        ),
        (
            "GET",
            format!("/api/v1/browse?path={}", encoded("data/../outside")),
            Value::Null,
            "path_outside_roots",
        ),
        (
            "GET",
            format!("/api/v1/restore/folders?path={}", encoded("outside")),
            Value::Null,
            "path_outside_roots",
        ),
        (
            "POST",
            format!("{of}/restore"),
            elsewhere("folder"),
            "restore_outside_inplace",
        ),
        (
            "POST",
            format!("{of}/restore/preview"),
            elsewhere("new"),
            "restore_outside_roots",
        ),
    ] {
        let (status, told) = ask(method, &path, body).await;
        assert_eq!((status, &told["error"]), (400, &json!(code)), "{path}: {told}");
    }
    let (_, tested) = ask("POST", &format!("/api/v1/storages/{far}/test"), Value::Null).await;
    assert_eq!(
        (&tested["code"], &tested["params"]["text"]),
        (&json!("folder_silent"), &json!(at("nas/backups")))
    );
    let (_, tested) = ask("POST", &format!("{repo}/test"), Value::Null).await;
    assert_eq!(tested["code"], "folder_silent", "{tested}");

    // A count has what answers, and says what does not; of nothing else there is nothing to count.
    let draft = |paths: &[&str]| json!({"name": "D", "paths": paths.iter().map(|name| at(name)).collect::<Vec<_>>()});
    let dry = "/api/v1/plans/dry-run";
    let (status, counted) = ask("POST", dry, draft(&["data/docs", "photos"])).await;
    assert_eq!(
        (status, &counted["files"], &counted["missing"]),
        (200, &json!(1), &json!([])),
        "{counted}"
    );
    assert_eq!(counted["silent"], json!([at("photos")]));
    // One that is mounted inside a folder is none of the plan's when it stays on the disk of that.
    for (stays, silent) in [(false, json!([at("data/far")])), (true, json!([]))] {
        let mut asked = draft(&["data"]);
        asked["one_file_system"] = json!(stays);
        let (status, counted) = ask("POST", dry, asked).await;
        assert_eq!(
            (status, &counted["files"], &counted["silent"]),
            (200, &json!(1), &silent),
            "{counted}"
        );
    }
    let (status, refused) = ask("POST", dry, draft(&["nas/photos"])).await;
    let problem = json!({"field": "paths", "code": "folder_silent", "params": {"path": at("nas/photos")}});
    assert_eq!((status, &refused["problems"][0]), (409, &problem));
    // A plan of theirs is saved as any other.
    let mut plan = draft(&["photos"]);
    plan.as_object_mut()
        .unwrap()
        .extend(json!({"storage": near, "path": "photos"}).as_object().unwrap().clone());
    assert_eq!(ask("POST", "/api/v1/plans", plan).await.0, 201);
    assert_eq!(ask("GET", "/api/v1/config", Value::Null).await.0, 200);
    // Nor is a storage that is outside, since root took its folder away from those that it may be in. Once the recovery
    // key of the new plan is saved, or that would bring back what the configuration was before.
    idle(&core).await;
    store.edit_config(|config| {
        let its = config.storages.iter_mut().find(|one| one.id == far).unwrap();
        its.location = at("outside");
        for repo in config.repos.iter_mut().filter(|repo| repo.storage == far) {
            repo.url = at("outside/docs");
        }
    });
    for path in [format!("/api/v1/storages/{far}/test"), format!("{repo}/test")] {
        let (_, tested) = ask("POST", &path, Value::Null).await;
        assert_eq!(tested["code"], "repo_outside_roots", "{path}: {tested}");
    }
    let (status, told) = ask("GET", &format!("{repo}/snapshots"), Value::Null).await;
    assert_eq!((status, &told["error"]), (409, &json!("repo_outside_roots")));
    drop(silence);
    let (status, folders) = ask("GET", &format!("/api/v1/browse?path={}", encoded("nas/photos")), Value::Null).await;
    assert_eq!((status, &folders["files"][0]["name"]), (200, &json!("b.jpg")));
}
