//! What is asked of Docker and Podman, each over the socket it listens on: the containers there
//! are, their volumes, what one of them was given, a program run inside one (the dump of a
//! database), and one to stand still while its files are read (still.rs). Podman speaks Docker's
//! API too, so there is one way for both.
//!
//! Whoever may write to such a socket can do anything on the machine. The core is root there
//! already, and asks only what is in this module; the gateway cannot open the socket, and no
//! request of the page is passed on to it. No program of theirs is started for it: `podman` has to
//! enter namespaces, which the sandbox of the packaged service forbids, and the container image
//! has neither of the two.

use std::path::{Path, PathBuf};
use std::time::Duration;

use bytes::{Buf as _, Bytes};
use http_body_util::{BodyExt as _, Full, Limited};
use hyper::body::Incoming;
use hyper::{Method, Request, Response, header};
use hyper_util::rt::TokioIo;
use serde_json::{Value, json};
use tokio::task::JoinHandle;

/// How long a daemon may take to answer a question.
const ANSWER_TIME: Duration = Duration::from_secs(if cfg!(test) { 2 } else { 10 });
/// The longest answer read: a container is told in about 2 KiB.
const MAX_ANSWER: usize = 16 * 1024 * 1024;
/// The head of each piece of a program's output: which output it is of, and how long it is.
const HEAD: usize = 8;
/// How long a program whose output ended may take to be told as ended, and how often it is asked.
const END_TIME: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 30 });
const END_POLL: Duration = Duration::from_millis(50);

// ---------------------------
//   Silence
// ---------------------------
/// Why a daemon gave no answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Silence {
    /// There is no such socket.
    Absent,
    /// Nobody listens on it: the daemon is stopped.
    Stopped,
    /// This service may not open it.
    Denied,
    /// It did not answer in so many seconds.
    Slow(u64),
    /// Anything else, in words.
    Failed(String),
}

// ---------------------------
//   Silence impl
// ---------------------------
impl Silence {
    /// What an error of the socket means.
    fn of(err: &std::io::Error) -> Self {
        match err.kind() {
            std::io::ErrorKind::NotFound => Self::Absent,
            std::io::ErrorKind::ConnectionRefused => Self::Stopped,
            std::io::ErrorKind::PermissionDenied => Self::Denied,
            _ => Self::Failed(err.to_string()),
        }
    }

    /// In words, for the log.
    pub fn text(&self) -> String {
        match self {
            Self::Absent => "there is no socket to ask it at".into(),
            Self::Stopped => "nobody answers at its socket".into(),
            Self::Denied => "this service may not open its socket".into(),
            Self::Slow(seconds) => format!("it did not answer in {seconds} seconds"),
            Self::Failed(text) => text.clone(),
        }
    }
}

// ---------------------------
//   Connection
// ---------------------------
/// The task that keeps a connection to a daemon, closed with it.
#[derive(Debug)]
struct Connection(JoinHandle<()>);

impl Drop for Connection {
    /// Close it.
    fn drop(&mut self) {
        self.0.abort();
    }
}

// ---------------------------
//   send
// ---------------------------
/// Send one request to the daemon at socket: its answer, whose body may go on for hours.
async fn send(
    socket: &Path,
    method: Method,
    path: &str,
    body: Option<&Value>,
) -> Result<(Response<Incoming>, Connection), Silence> {
    let stream = tokio::net::UnixStream::connect(socket)
        .await
        .map_err(|err| Silence::of(&err))?;
    let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
        .await
        .map_err(|err| Silence::Failed(err.to_string()))?;
    let connection = Connection(tokio::spawn(async move {
        let _ = connection.await;
    }));
    // No version in the path: each daemon then answers with its own, and none is too old for it.
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, "localhost")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Full::new(body.map_or_else(Bytes::new, |body| Bytes::from(body.to_string()))))
        .map_err(|err| Silence::Failed(err.to_string()))?;
    let answer = sender
        .send_request(request)
        .await
        .map_err(|err| Silence::Failed(err.to_string()))?;
    Ok((answer, connection))
}

// ---------------------------
//   ask
// ---------------------------
/// Ask the daemon at socket: the status and the JSON of its answer (null for none).
pub async fn ask(socket: &Path, method: Method, path: &str, body: Option<&Value>) -> Result<(u16, Value), Silence> {
    ask_within(ANSWER_TIME, socket, method, path, body).await
}

/// The same, of something that takes as long as limit to be done.
pub async fn ask_within(
    limit: Duration,
    socket: &Path,
    method: Method,
    path: &str,
    body: Option<&Value>,
) -> Result<(u16, Value), Silence> {
    let asked = async {
        let (answer, _connection) = send(socket, method, path, body).await?;
        read_whole(answer).await
    };
    let slow = Err(Silence::Slow(limit.as_secs()));
    tokio::time::timeout(limit, asked).await.unwrap_or(slow)
}

/// The status and the JSON of an answer that ends.
async fn read_whole(answer: Response<Incoming>) -> Result<(u16, Value), Silence> {
    let status = answer.status().as_u16();
    let read = Limited::new(answer.into_body(), MAX_ANSWER).collect().await;
    let read = read
        .map_err(|_| Silence::Failed("its answer is too long, or was cut".into()))?
        .to_bytes();
    if read.is_empty() {
        return Ok((status, Value::Null));
    }
    let value = serde_json::from_slice(&read)
        .map_err(|_| Silence::Failed(format!("its answer (HTTP {status}) is not one of Docker's")))?;
    Ok((status, value))
}

// ---------------------------
//   refusal
// ---------------------------
/// What a daemon says of a request it refused.
pub fn refusal(status: u16, answer: &Value) -> String {
    let said = answer["message"].as_str().unwrap_or_default().trim();
    if said.is_empty() {
        format!("it answered HTTP {status}")
    } else {
        said.to_string()
    }
}

// ---------------------------
//   Exec
// ---------------------------
/// A program to run inside a container.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exec {
    /// The socket of the daemon that runs it.
    pub socket: PathBuf,
    /// The container, by its name or ID: letters, digits and a few signs (config.rs checks it).
    pub container: String,
    /// The user of the container it runs as, "" for the container's own.
    pub user: String,
    /// The program and its arguments.
    pub args: Vec<String>,
    /// Its environment, besides the container's.
    pub env: Vec<(String, String)>,
}

// ---------------------------
//   Exec impl
// ---------------------------
impl Exec {
    /// Start it: what it writes, to be read as it comes.
    pub async fn start(&self) -> Result<Running, String> {
        let words = |silence: Silence| silence.text();
        let wanted = json!({
            "AttachStdout": true,
            "AttachStderr": true,
            "Tty": false,
            "User": self.user,
            "Cmd": self.args,
            "Env": self.env.iter().map(|(name, value)| format!("{name}={value}")).collect::<Vec<_>>(),
        });
        let path = format!("/containers/{}/exec", self.container);
        let (status, made) = ask(&self.socket, Method::POST, &path, Some(&wanted)).await.map_err(words)?;
        let id = made["Id"].as_str().unwrap_or_default();
        if status != 201 || id.is_empty() || !id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(refusal(status, &made));
        }
        let (path, start) = (format!("/exec/{id}/start"), json!({"Detach": false, "Tty": false}));
        let slow = Silence::Slow(ANSWER_TIME.as_secs());
        let started = tokio::time::timeout(ANSWER_TIME, send(&self.socket, Method::POST, &path, Some(&start))).await;
        let (answer, connection) = started.unwrap_or_else(|_| Err(slow.clone())).map_err(words)?;
        if answer.status() != hyper::StatusCode::OK {
            let read = tokio::time::timeout(ANSWER_TIME, read_whole(answer)).await;
            let (status, said) = read.unwrap_or(Err(slow)).map_err(words)?;
            return Err(refusal(status, &said));
        }
        Ok(Running {
            body: answer.into_body(),
            read: Bytes::new(),
            pieces: Pieces::default(),
            socket: self.socket.clone(),
            id: id.to_string(),
            _connection: connection,
        })
    }
}

// ---------------------------
//   Output
// ---------------------------
/// Which output of a program something comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Output {
    /// What it gives.
    Out,
    /// What it says went wrong.
    Err,
}

// ---------------------------
//   Running
// ---------------------------
/// A program that runs inside a container. Dropped, its output is no longer read: the program goes
/// on to its end all the same, as with docker exec, since no daemon is asked to end one.
#[derive(Debug)]
pub struct Running {
    /// What it writes, both outputs together.
    body: Incoming,
    /// What was read of it and not yet given.
    read: Bytes,
    /// Takes the two apart.
    pieces: Pieces,
    /// The daemon that runs it.
    socket: PathBuf,
    /// The daemon's ID of it.
    id: String,
    /// The connection it is read on.
    _connection: Connection,
}

// ---------------------------
//   Running impl
// ---------------------------
impl Running {
    /// The next thing it wrote, None once it wrote all.
    pub async fn next(&mut self) -> Result<Option<(Output, Bytes)>, String> {
        loop {
            if let Some(piece) = self.pieces.take(&mut self.read)? {
                return Ok(Some(piece));
            }
            match self.body.frame().await {
                Some(Ok(frame)) => self.read = frame.into_data().unwrap_or_default(),
                Some(Err(err)) => return Err(format!("the connection was cut: {err}")),
                None if self.pieces.between() => return Ok(None),
                None => return Err("the connection was cut".into()),
            }
        }
    }

    /// How it ended, once it wrote all: its exit code. A program that could not start has one too,
    /// and what the daemon says of it is then among its outputs.
    pub async fn exit_code(self) -> Result<i64, String> {
        let path = format!("/exec/{}/json", self.id);
        let begun = tokio::time::Instant::now();
        loop {
            let (status, told) = ask(&self.socket, Method::GET, &path, None).await.map_err(|err| err.text())?;
            match (status, told["Running"].as_bool(), told["ExitCode"].as_i64()) {
                (200, Some(false), Some(code)) => return Ok(code),
                (200, _, _) if begun.elapsed() < END_TIME => tokio::time::sleep(END_POLL).await,
                (200, _, _) => return Err("nobody can tell how it ended".into()),
                _ => return Err(refusal(status, &told)),
            }
        }
    }
}

// ---------------------------
//   Pieces
// ---------------------------
/// Takes apart the two outputs of a program, which a daemon sends together: before each piece
/// comes which one it is of (1 what it gives, 2 what it says, 3 what the daemon says) and, after
/// three empty bytes, how long it is.
#[derive(Debug, Default)]
struct Pieces {
    /// What was read of a head, until it is whole.
    head: Vec<u8>,
    /// The piece being read: of which output, and how much of it is still to come.
    piece: Option<(Output, usize)>,
}

// ---------------------------
//   Pieces impl
// ---------------------------
impl Pieces {
    /// What comes next in read, taken out of it; None when there is no more. A piece is given as
    /// it comes, whole or not.
    fn take(&mut self, read: &mut Bytes) -> Result<Option<(Output, Bytes)>, String> {
        while !read.is_empty() {
            if let Some((output, left)) = self.piece {
                let part = read.split_to(left.min(read.len()));
                self.piece = Some((output, left - part.len())).filter(|(_, left)| *left > 0);
                return Ok(Some((output, part)));
            }
            let more = read.split_to((HEAD - self.head.len()).min(read.len()));
            self.head.extend_from_slice(&more);
            if self.head.len() < HEAD {
                continue;
            }
            let mut head = Bytes::from(std::mem::take(&mut self.head));
            let (kind, _) = (head.get_u8(), head.split_to(3));
            let output = match kind {
                1 => Output::Out,
                2 | 3 => Output::Err,
                _ => return Err("its output is not as Docker sends it".into()),
            };
            self.piece = usize::try_from(head.get_u32())
                .ok()
                .filter(|left| *left > 0)
                .map(|left| (output, left));
        }
        Ok(None)
    }

    /// Whether all that came is whole.
    fn between(&self) -> bool {
        self.head.is_empty() && self.piece.is_none()
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::procs::lock;
    use axum::extract::{Path as Named, State};
    use axum::http::StatusCode;
    use axum::routing::{get, post};
    use axum::{Json, Router};
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex};

    /// What a fake daemon answers.
    #[derive(Debug, Default)]
    pub struct Answers {
        /// The containers it lists (/containers/json).
        pub list: Value,
        /// What it says of each when asked (/containers/NAME/json).
        pub whole: BTreeMap<String, Value>,
        /// The volumes it lists (/volumes), null for a daemon that says nothing of them.
        pub volumes: Value,
        /// What a program run in a container writes, as pieces: (1 out, 2 err), and its text.
        pub output: Vec<(u8, Vec<u8>)>,
        /// How that program ends.
        pub code: i64,
        /// How many bytes of its output come before the connection is cut.
        pub cut: Option<usize>,
        /// It takes longer than anybody waits.
        pub slow: bool,
        /// The same for what it says of these containers alone.
        pub stuck: Vec<String>,
        /// It refuses everything with this.
        pub refuses: Option<u16>,
        /// It does what it is asked: it stops, pauses and starts its containers, and tells of each one how it is
        /// besides what is in whole. Each writes how it is in a file with its name in this folder, as an app writes its own.
        pub acts: Option<PathBuf>,
        /// What it does not do, and says why: "start app".
        pub cannot: BTreeMap<String, String>,
        /// How long each of these takes: "stop app".
        pub takes: BTreeMap<String, Duration>,
        /// Those that end by themselves as soon as they are started, with this code.
        pub dies: BTreeMap<String, i64>,
        /// What it was asked: the method, the path and the body.
        pub asked: Vec<(String, String, Value)>,
    }

    impl Answers {
        /// One of the list, by its ID or its name.
        fn found(&mut self, named: &str) -> Option<&mut Value> {
            let list = self.list.as_array_mut()?;
            list.iter_mut()
                .find(|one| one["Id"] == named || one["Names"][0] == format!("/{named}"))
        }

        /// Its name.
        fn name(one: &Value) -> String {
            one["Names"][0]
                .as_str()
                .unwrap_or_default()
                .trim_start_matches('/')
                .to_string()
        }

        /// A container is so from now on, and writes it.
        pub fn is_now(&mut self, named: &str, state: &str) {
            let folder = self.acts.clone();
            let Some(one) = self.found(named) else { return };
            one["State"] = json!(state);
            if let Some(folder) = folder {
                std::fs::write(folder.join(Self::name(one)), state).unwrap();
            }
        }

        /// What it tells of one alone.
        fn whole_of(&mut self, named: &str) -> Option<Value> {
            if self.acts.is_none() {
                return self.whole.get(named).cloned();
            }
            let one = self.found(named)?.clone();
            let state = one["State"].as_str().unwrap_or_default().to_string();
            let more = self.whole.get(&Self::name(&one)).cloned().unwrap_or(Value::Null);
            let runs = ["running", "paused", "restarting"].contains(&state.as_str());
            let (paused, restarts) = (state == "paused", state == "restarting");
            let mut whole = json!({
                "Id": one["Id"], "Name": one["Names"][0],
                "State": {"Status": state, "Running": runs, "Paused": paused, "Restarting": restarts, "ExitCode": 0},
                "HostConfig": {"AutoRemove": false}, "Config": {"Env": []},
            });
            for (part, values) in more.as_object().into_iter().flatten() {
                for (key, value) in values.as_object().into_iter().flatten() {
                    whole[part][key] = value.clone();
                }
            }
            Some(whole)
        }
    }

    /// A daemon that answers on a socket of its own.
    pub struct Fake {
        /// Its socket.
        pub socket: PathBuf,
        /// What it answers.
        pub answers: Arc<Mutex<Answers>>,
    }

    impl Fake {
        /// Start one, at name in dir, with these containers.
        pub fn start(dir: &Path, name: &str, list: Value) -> Self {
            let answers = Arc::new(Mutex::new(Answers {
                list,
                ..Answers::default()
            }));
            let socket = dir.join(name);
            let listener = tokio::net::UnixListener::bind(&socket).unwrap();
            let router = Router::new()
                .route("/containers/json", get(list_of))
                .route("/containers/{name}/json", get(whole_of))
                .route("/containers/{name}/exec", post(exec_of))
                .route("/containers/{name}/{what}", post(does))
                .route("/volumes", get(volumes_of))
                .route("/exec/{id}/start", post(start_of))
                .route("/exec/{id}/json", get(end_of))
                .with_state(Arc::clone(&answers));
            tokio::spawn(async move { axum::serve(listener, router).await });
            Self { socket, answers }
        }

        /// Change what it answers.
        pub fn set(&self, change: impl FnOnce(&mut Answers)) {
            change(&mut lock(&self.answers));
        }

        /// The paths it was asked, in order.
        pub fn paths(&self) -> Vec<String> {
            lock(&self.answers).asked.iter().map(|(_, path, _)| path.clone()).collect()
        }

        /// What it was asked to do to its containers since it was last looked at, in order: "stop app".
        pub fn done(&self) -> Vec<String> {
            let mut answers = lock(&self.answers);
            let asked = std::mem::take(&mut answers.asked);
            let posts = asked.iter().filter(|(method, _, _)| method == "POST");
            let read = posts.filter_map(|(_, path, _)| {
                let (named, what) = path.strip_prefix("/containers/")?.split_once('/')?;
                let one = answers.found(named)?;
                Some(format!("{} {}", what.split('?').next()?, Answers::name(one)))
            });
            read.collect()
        }
    }

    type Shared = State<Arc<Mutex<Answers>>>;
    type Answer = Result<(StatusCode, Json<Value>), (StatusCode, Json<Value>)>;

    /// Note a request; the refusal of a daemon that refuses, after the wait of one that is slow.
    async fn asked(
        answers: &Mutex<Answers>,
        method: &str,
        path: String,
        body: Value,
    ) -> Result<(), (StatusCode, Json<Value>)> {
        let (slow, refuses) = {
            let mut answers = lock(answers);
            answers.asked.push((method.into(), path, body));
            (answers.slow, answers.refuses)
        };
        if slow {
            tokio::time::sleep(Duration::from_secs(60)).await;
        }
        refuses.map_or(Ok(()), |status| {
            Err((StatusCode::from_u16(status).unwrap(), Json(json!({"message": "not today"}))))
        })
    }

    /// The list.
    async fn list_of(State(answers): Shared, uri: axum::http::Uri) -> Answer {
        asked(&answers, "GET", uri.to_string(), Value::Null).await?;
        Ok((StatusCode::OK, Json(lock(&answers).list.clone())))
    }

    /// The volumes.
    async fn volumes_of(State(answers): Shared) -> Answer {
        asked(&answers, "GET", "/volumes".into(), Value::Null).await?;
        let volumes = lock(&answers).volumes.clone();
        Ok((StatusCode::OK, Json(json!({"Volumes": volumes, "Warnings": null}))))
    }

    /// One container.
    async fn whole_of(State(answers): Shared, Named(name): Named<String>) -> Answer {
        asked(&answers, "GET", format!("/containers/{name}/json"), Value::Null).await?;
        let (whole, stuck) = {
            let mut answers = lock(&answers);
            (answers.whole_of(&name), answers.stuck.contains(&name))
        };
        if stuck {
            tokio::time::sleep(Duration::from_secs(60)).await;
        }
        whole.map_or_else(
            || {
                Err((
                    StatusCode::NOT_FOUND,
                    Json(json!({"message": format!("No such container: {name}")})),
                ))
            },
            |whole| Ok((StatusCode::OK, Json(whole))),
        )
    }

    /// A program to run.
    async fn exec_of(State(answers): Shared, Named(name): Named<String>, Json(body): Json<Value>) -> Answer {
        asked(&answers, "POST", format!("/containers/{name}/exec"), body).await?;
        if name == "stopped" {
            let said = json!({"message": "container stopped is not running"});
            return Err((StatusCode::CONFLICT, Json(said)));
        }
        Ok((StatusCode::CREATED, Json(json!({"Id": "ab12"}))))
    }

    /// Something to be done to a container: stop, start, pause, unpause.
    async fn does(
        State(answers): Shared,
        Named((named, what)): Named<(String, String)>,
        uri: axum::http::Uri,
    ) -> axum::response::Response {
        use axum::response::IntoResponse as _;
        if let Err(refused) = asked(&answers, "POST", uri.to_string(), Value::Null).await {
            return refused.into_response();
        }
        let refused = |status: StatusCode, said: String| (status, Json(json!({"message": said}))).into_response();
        let (state, cannot, takes, name) = {
            let mut answers = lock(&answers);
            let Some(one) = answers.found(&named).map(|one| one.clone()) else {
                return refused(StatusCode::NOT_FOUND, format!("No such container: {named}"));
            };
            let (state, name) = (one["State"].as_str().unwrap_or_default().to_string(), Answers::name(&one));
            let act = format!("{what} {name}");
            (
                state,
                answers.cannot.get(&act).cloned(),
                answers.takes.get(&act).copied(),
                name,
            )
        };
        if let Some(why) = cannot {
            return refused(StatusCode::INTERNAL_SERVER_ERROR, why);
        }
        tokio::time::sleep(takes.unwrap_or_default()).await;
        let (from, to) = match what.as_str() {
            "stop" => (vec!["running", "restarting", "paused"], "exited"),
            "start" => (vec!["exited", "created"], "running"),
            "pause" => (vec!["running"], "paused"),
            "unpause" => (vec!["paused"], "running"),
            _ => return StatusCode::NOT_FOUND.into_response(),
        };
        if !from.contains(&state.as_str()) {
            return match what.as_str() {
                "stop" | "start" => StatusCode::NOT_MODIFIED.into_response(),
                _ => refused(StatusCode::CONFLICT, format!("cannot {what} {name}: it is {state}")),
            };
        }
        let mut answers = lock(&answers);
        answers.is_now(&named, to);
        if let Some(code) = answers.dies.get(&name).copied().filter(|_| what == "start") {
            answers.is_now(&named, "exited");
            answers.whole.insert(name, json!({"State": {"ExitCode": code}}));
        }
        StatusCode::NO_CONTENT.into_response()
    }

    /// Its output, in the pieces a daemon makes, read by who asks in others.
    async fn start_of(State(answers): Shared, Named(id): Named<String>, Json(body): Json<Value>) -> axum::response::Response {
        use axum::response::IntoResponse as _;
        if let Err(refused) = asked(&answers, "POST", format!("/exec/{id}/start"), body).await {
            return refused.into_response();
        }
        let (output, cut) = {
            let answers = lock(&answers);
            (answers.output.clone(), answers.cut)
        };
        let mut whole = Vec::new();
        for (kind, text) in output {
            whole.extend([kind, 0, 0, 0]);
            whole.extend(u32::try_from(text.len()).unwrap().to_be_bytes());
            whole.extend(text);
        }
        whole.truncate(cut.unwrap_or(whole.len()));
        // Seven bytes at a time: no head comes whole.
        let parts: Vec<Result<Bytes, std::io::Error>> = whole.chunks(7).map(|part| Ok(Bytes::copy_from_slice(part))).collect();
        axum::body::Body::from_stream(futures_util::stream::iter(parts)).into_response()
    }

    /// How it ended.
    async fn end_of(State(answers): Shared, Named(id): Named<String>) -> Answer {
        asked(&answers, "GET", format!("/exec/{id}/json"), Value::Null).await?;
        let code = lock(&answers).code;
        Ok((StatusCode::OK, Json(json!({"Running": false, "ExitCode": code}))))
    }

    /// A dump to run in container.
    fn exec(socket: &Path, container: &str) -> Exec {
        Exec {
            socket: socket.to_path_buf(),
            container: container.into(),
            user: "postgres".into(),
            args: vec!["pg_dumpall".into(), "--no-password".into()],
            env: vec![("PGPASSWORD".into(), "made=up".into())],
        }
    }

    /// Both outputs of a program, and its exit code or what went wrong.
    async fn whole(exec: &Exec) -> (Vec<u8>, Vec<u8>, Result<i64, String>) {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let mut running = match exec.start().await {
            Ok(running) => running,
            Err(text) => return (out, err, Err(text)),
        };
        loop {
            match running.next().await {
                Ok(Some((Output::Out, piece))) => out.extend_from_slice(&piece),
                Ok(Some((Output::Err, piece))) => err.extend_from_slice(&piece),
                Ok(None) => return (out, err, running.exit_code().await),
                Err(text) => return (out, err, Err(text)),
            }
        }
    }

    #[tokio::test]
    async fn a_program_in_a_container() {
        let dir = tempfile::tempdir().unwrap();
        let fake = Fake::start(dir.path(), "d.sock", json!([]));
        let long = vec![b'x'; 100_000];
        fake.set(|answers| {
            answers.output = vec![
                (1, b"CREATE ROLE a;\n".to_vec()),
                (2, b"a warning\n".to_vec()),
                (1, Vec::new()),
                (1, long.clone()),
                (3, b"said by the daemon\n".to_vec()),
            ];
        });
        let (out, err, code) = whole(&exec(&fake.socket, "db-1")).await;
        assert_eq!(out, [&b"CREATE ROLE a;\n"[..], &long].concat());
        assert_eq!(err, b"a warning\nsaid by the daemon\n");
        assert_eq!(code, Ok(0));
        let asked = lock(&fake.answers).asked.clone();
        let (method, path, body) = &asked[0];
        assert_eq!((method.as_str(), path.as_str()), ("POST", "/containers/db-1/exec"));
        assert_eq!(body["Cmd"], json!(["pg_dumpall", "--no-password"]));
        assert_eq!(body["User"], "postgres");
        assert_eq!(body["Env"], json!(["PGPASSWORD=made=up"]));
        assert_eq!((&body["Tty"], &body["AttachStdout"]), (&json!(false), &json!(true)));
        assert_eq!(asked[1].2, json!({"Detach": false, "Tty": false}));
        assert_eq!(asked[2].1, "/exec/ab12/json");
    }

    #[tokio::test]
    async fn a_program_that_fails_is_told_as_such() {
        let dir = tempfile::tempdir().unwrap();
        let fake = Fake::start(dir.path(), "d.sock", json!([]));
        // Docker says on the output that there is no such program: only the code tells it.
        fake.set(|answers| {
            answers.output = vec![(1, b"OCI runtime exec failed\n".to_vec())];
            answers.code = 126;
        });
        assert_eq!(whole(&exec(&fake.socket, "db-1")).await.2, Ok(126));
        // Cut in the middle of a piece, and in the middle of a head.
        for cut in [20, 3] {
            fake.set(|answers| answers.cut = Some(cut));
            let (_, _, ended) = whole(&exec(&fake.socket, "db-1")).await;
            assert_eq!(ended, Err("the connection was cut".into()), "{cut}");
        }
        // A container that does not run, and a daemon that refuses.
        let (_, _, ended) = whole(&exec(&fake.socket, "stopped")).await;
        assert_eq!(ended, Err("container stopped is not running".into()));
        fake.set(|answers| answers.refuses = Some(500));
        assert_eq!(whole(&exec(&fake.socket, "db-1")).await.2, Err("not today".into()));
        // Something else than two outputs.
        fake.set(|answers| {
            answers.refuses = None;
            answers.cut = None;
            answers.output = vec![(9, b"?".to_vec())];
        });
        let (_, _, ended) = whole(&exec(&fake.socket, "db-1")).await;
        assert_eq!(ended, Err("its output is not as Docker sends it".into()));
    }

    #[tokio::test]
    async fn a_daemon_that_is_silent() {
        let dir = tempfile::tempdir().unwrap();
        let list = |socket: PathBuf| async move { ask(&socket, Method::GET, "/containers/json", None).await };
        assert_eq!(list(dir.path().join("none")).await, Err(Silence::Absent));
        // A socket whose daemon is gone.
        let left = dir.path().join("left");
        drop(std::os::unix::net::UnixListener::bind(&left).unwrap());
        assert_eq!(list(left).await, Err(Silence::Stopped));
        let fake = Fake::start(dir.path(), "d.sock", json!([{"Id": "x"}]));
        assert_eq!(list(fake.socket.clone()).await, Ok((200, json!([{"Id": "x"}]))));
        fake.set(|answers| answers.refuses = Some(400));
        let (status, said) = list(fake.socket.clone()).await.unwrap();
        assert_eq!(refusal(status, &said), "not today");
        assert_eq!(refusal(500, &Value::Null), "it answered HTTP 500");
        fake.set(|answers| answers.slow = true);
        let slow = list(fake.socket.clone()).await.unwrap_err();
        assert_eq!(
            (slow.text().as_str(), slow),
            ("it did not answer in 2 seconds", Silence::Slow(2))
        );
    }
}
