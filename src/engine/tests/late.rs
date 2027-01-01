//! With the real engine, a storage whose lists are late: what was put there is shown only after a while, and what was deleted is
//! listed for as long. A REST server of restic's kind, in memory.

use super::*;
use axum::body::{Body, to_bytes};
use axum::extract::{Request, State};
use axum::http::{Method, StatusCode, header};
use axum::response::Response;

/// A file of the server: its content, when it came or went, and whether it is there.
type Stored = (Vec<u8>, Instant, bool);

/// The server: its files by their paths, and how late its lists are.
#[derive(Clone)]
struct Server {
    /// The files.
    files: Arc<Mutex<BTreeMap<String, Stored>>>,
    /// By how much its lists are late.
    late: Duration,
}

// ---------------------------
//   answer
// ---------------------------
/// The answer to one request, as the protocol of restic's REST server has it.
async fn answer(State(server): State<Server>, request: Request) -> Response {
    let (head, body) = request.into_parts();
    let body = to_bytes(body, usize::MAX).await.unwrap();
    let path = head.uri.path().to_string();
    let mut files = lock(&server.files);
    let plain = |status: StatusCode| Response::builder().status(status).body(Body::empty()).unwrap();
    if path.ends_with('/') {
        // Locks and keys are listed at once: without them nothing is tried here.
        let late = ["/index/", "/snapshots/", "/data/"].iter().any(|kind| path.ends_with(kind));
        let shown = |(_, at, there): &Stored| *there == (!late || at.elapsed() >= server.late);
        let all = files.iter().filter(|(name, one)| name.starts_with(&path) && shown(one));
        let all = all.map(|(name, (content, ..))| json!({"name": name.rsplit('/').next(), "size": content.len()}));
        let list = Value::Array(all.collect()).to_string();
        let kind = "application/vnd.x.restic.rest.v2";
        return Response::builder()
            .header(header::CONTENT_TYPE, kind)
            .body(list.into())
            .unwrap();
    }
    let there = files.get(&path).is_some_and(|(_, _, there)| *there);
    match head.method {
        Method::POST if there => plain(StatusCode::FORBIDDEN),
        Method::POST => {
            files.insert(path, (body.to_vec(), Instant::now(), true));
            plain(StatusCode::OK)
        }
        _ if !there => plain(StatusCode::NOT_FOUND),
        Method::DELETE => {
            let one = files.get_mut(&path).unwrap();
            (one.1, one.2) = (Instant::now(), false);
            plain(StatusCode::OK)
        }
        _ => {
            let content = files[&path].0.clone();
            let asked = head
                .headers
                .get(header::RANGE)
                .and_then(|range| range.to_str().ok()?.strip_prefix("bytes="));
            let part = asked.and_then(|range| range.split_once('-')).map(|(from, to)| {
                let from: usize = from.parse().unwrap();
                from..to.parse().map_or(content.len(), |to: usize| (to + 1).min(content.len()))
            });
            let status = if part.is_some() {
                StatusCode::PARTIAL_CONTENT
            } else {
                StatusCode::OK
            };
            let content = part.map_or_else(|| content.clone(), |part| content[part].to_vec());
            let answer = Response::builder()
                .status(status)
                .header(header::CONTENT_LENGTH, content.len());
            let content = if head.method == Method::HEAD {
                Body::empty()
            } else {
                content.into()
            };
            answer.body(content).unwrap()
        }
    }
}

/// A prune that begins as soon as a backup has ended does not see its snapshot, and deleted the data of it, a success; a check
/// after it found the index that the prune had deleted still listed, and said that the repository was damaged. Both wait until
/// the lists are right, and all is there. Skipped without the engine that QUICKREST_TEST_ENGINE names.
#[tokio::test(flavor = "multi_thread")]
async fn real_engine_waits_for_a_list_that_is_late() {
    let dir = tempfile::tempdir().unwrap();
    let Some(restic) = real_restic(dir.path()) else { return };
    let (engine, _, _) = setup_by(dir.path(), store_in(dir.path()), restic).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("http://{}/", listener.local_addr().unwrap());
    let server = Server {
        files: Arc::default(),
        late: Duration::from_secs(3),
    };
    let served = axum::Router::new().fallback(answer).with_state(server);
    let serving = tokio::spawn(async move { axum::serve(listener, served).await.unwrap() });
    let far = json!({"name": "Far", "kind": "rest", "location": address});
    let far = engine.store.save_storage(None, &far).await.unwrap().id;
    let plan = plan_on(
        &engine.store,
        dir.path(),
        &far,
        "docs",
        json!({"forget": false, "retries": 0}),
    )
    .await
    .id;
    let target = engine.store.target(engine.store.config().repo(&plan).unwrap(), None).unwrap();
    let (init, never) = (["init".to_string()], CancellationToken::new());
    let made = engine.restic.run(&target, &init, None, None, None, false, &never).await;
    assert_eq!(made.unwrap().exit_code, 0);
    let well = async |kind: &str| {
        let of = (kind == BACKUP).then_some(plan.as_str());
        let told = run(&engine, kind, &plan, of, Value::Null).await.with_log();
        assert_eq!(told["status"], json!(SUCCESS), "{told}");
        told["log"].to_string()
    };
    let file = dir.path().join("data/docs/a.txt");
    for content in ["of the first backup", "of the second, which nobody else has"] {
        std::fs::write(&file, content).unwrap();
        well(BACKUP).await;
    }
    assert!(well(PRUNE).await.contains("does not show the snapshot of"));
    for kind in [CHECK, VERIFY] {
        well(kind).await;
    }
    serving.abort();
}
