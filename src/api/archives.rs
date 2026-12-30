//! The files prepared for download (archives.rs): asking for one, those that are ready, taking one, whole or
//! from where a download broke off, and deleting it.

use std::io::SeekFrom;

use tokio::io::{AsyncReadExt as _, AsyncSeekExt as _};

use super::snapshots::{download_name, snapshot_and_path};
use super::{
    App, Body, Bytes, DOWNLOAD_CHUNK, HEADER_CLIENT, HEADER_USER, HashMap, HeaderMap, HeaderValue, IntoResponse, Json, Method,
    NON_ALPHANUMERIC, Path, Response, State, StatusCode, Value, blocking, error, header, header_name, header_text, heard_all,
    json, read_json, submit, utf8_percent_encode,
};
use crate::archives::Archive;
use crate::consts::SOURCE_QUICKREST;
use crate::deletions::SHORT_ID;
use crate::engine::{ARCHIVE, NOTIFY};

// ---------------------------
//   line
// ---------------------------
/// The audit's line for a file prepared for download: what was done with it, by who asks in headers. The path
/// comes last: however long it is, who it was and from where are before it.
fn line(done: &str, repo: &str, snapshot: &str, path: &str, archive: &str, headers: &HeaderMap) -> String {
    let snapshot = match snapshot {
        "latest" => "the newest snapshot".to_string(),
        id => format!("snapshot {}", crate::text::clip(id, SHORT_ID)),
    };
    let archive = if archive.is_empty() {
        String::new()
    } else {
        format!(" as {archive}")
    };
    format!(
        "{done} from {snapshot} of {repo} by {:?} from {:?}: {path:?}{archive}",
        header_name(headers, HEADER_USER),
        header_text(headers, HEADER_CLIENT)
    )
}

/// The name of a repository, for the audit.
fn name_of(app: &App, repo: &str) -> String {
    let config = app.parts.store.config();
    config.repo(repo).map(|repo| repo.name.clone()).unwrap_or_default()
}

// ---------------------------
//   shown
// ---------------------------
/// One that is ready, for the page: with the name of its file, and when it goes.
fn shown(one: &Archive, hours: i64) -> Value {
    let mut told = json!(one);
    told["name"] = json!(download_name(&one.path, &one.archive).1);
    told["ends"] = json!(one.ends(hours));
    told
}

// ---------------------------
//   post_archive
// ---------------------------
/// Prepare a folder of a snapshot as a zip or a tar ("archive"), or a file of it as it is, for a later download:
/// 202 with the operation. With "notify" it is notified once it is ready.
pub(super) async fn post_archive(
    State(app): State<App>,
    Path(id): Path<String>,
    asked_by: HeaderMap,
    body: Bytes,
) -> Response {
    let data = match read_json(&body) {
        Ok(data) => data,
        Err(response) => return response,
    };
    if app.parts.store.config().repo(&id).is_none() {
        return error(404, "not_found");
    }
    let text = |name: &str| data.get(name).and_then(Value::as_str).map(str::to_string);
    let query = ["snapshot", "path"].into_iter();
    let query: HashMap<String, String> = query.filter_map(|name| Some((name.to_string(), text(name)?))).collect();
    let (snapshot, path) = match snapshot_and_path(&query) {
        Ok(found) => found,
        Err(response) => return response,
    };
    let archive = text("archive").unwrap_or_default();
    if !["", "zip", "tar"].contains(&archive.as_str()) {
        return error(400, "archive_invalid");
    }
    let notify = match data.get(NOTIFY) {
        None | Some(Value::Null) => false,
        Some(Value::Bool(notify)) => *notify,
        Some(_) => return error(400, "invalid_document"),
    };
    app.audit.write(&line(
        "File prepared for download",
        &name_of(&app, &id),
        &snapshot,
        &path,
        &archive,
        &asked_by,
    ));
    let by = header_name(&asked_by, HEADER_USER);
    let params = json!({"snapshot": snapshot, "path": path, "archive": archive, "by": by, NOTIFY: notify});
    submit(&app.parts, ARCHIVE, &id, None, params).await
}

// ---------------------------
//   get_archives
// ---------------------------
/// The files of a repository that are ready, the last one first.
pub(super) async fn get_archives(State(app): State<App>, Path(id): Path<String>) -> Response {
    let config = app.parts.store.config();
    if config.repo(&id).is_none() {
        return error(404, "not_found");
    }
    let hours = config.settings.archive_hours;
    // Beside: one that is large takes a moment to delete, and those that are ready wait for it.
    let archives = app.parts.engine.archives().cloned();
    let ready = match blocking(move || archives.map(|all| all.of(&id)).unwrap_or_default()).await {
        Ok(ready) => ready,
        Err(response) => return response,
    };
    let ready: Vec<Value> = ready.iter().map(|one| shown(one, hours)).collect();
    Json(json!({"archives": ready, "hours": hours})).into_response()
}

// ---------------------------
//   get_all_archives
// ---------------------------
/// The files that are ready, of every repository, the last one first.
pub(super) async fn get_all_archives(State(app): State<App>) -> Response {
    let hours = app.parts.store.config().settings.archive_hours;
    let archives = app.parts.engine.archives().cloned();
    match blocking(move || archives.map(|every| every.all()).unwrap_or_default()).await {
        Ok(ready) => {
            let ready: Vec<Value> = ready.iter().map(|one| shown(one, hours)).collect();
            Json(json!({"archives": ready, "hours": hours})).into_response()
        }
        Err(response) => response,
    }
}

// ---------------------------
//   part_asked
// ---------------------------
/// The part of a file of so many bytes that a Range header asks for, first and last byte: None for all of it
/// (no header, one of another unit, or of more than one part, which may be answered whole), Err for a part that
/// is not there.
fn part_asked(range: Option<&str>, size: u64) -> Result<Option<(u64, u64)>, ()> {
    let Some(asked) = range.and_then(|range| range.trim().strip_prefix("bytes=")) else {
        return Ok(None);
    };
    let Some((from, to)) = asked.split_once('-').filter(|_| !asked.contains(',')) else {
        return Ok(None);
    };
    let (from, to) = (from.trim(), to.trim());
    let number = |text: &str| text.parse::<u64>().ok();
    let (first, last) = if from.is_empty() {
        // The last so many bytes.
        let Some(count) = number(to) else { return Ok(None) };
        if count == 0 {
            return Err(());
        }
        (size.saturating_sub(count), size.saturating_sub(1))
    } else {
        let Some(first) = number(from) else { return Ok(None) };
        let last = if to.is_empty() { Some(u64::MAX) } else { number(to) };
        let Some(last) = last.filter(|last| *last >= first) else {
            return Ok(None);
        };
        (first, last.min(size.saturating_sub(1)))
    };
    if first < size { Ok(Some((first, last))) } else { Err(()) }
}

// ---------------------------
//   get_archive
// ---------------------------
/// Take a file that is ready: with its size, and from where a download broke off when the browser asks so
/// (Range). It goes in the audit log each time it is begun; what goes on from the middle is the same download.
pub(super) async fn get_archive(
    State(app): State<App>,
    Path((id, one)): Path<(String, String)>,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let Some(archives) = app.parts.engine.archives().cloned() else {
        return error(404, "archive_gone");
    };
    let folder = [archives.folder().to_string_lossy().into_owned()];
    if let Err(silent) = heard_all(&folder, &folder).await {
        return silent;
    }
    let repo = id.clone();
    let (archive, file) = match blocking(move || archives.open(&repo, &one)).await {
        Ok(Some(found)) => found,
        Ok(None) => return error(404, "archive_gone"),
        Err(response) => return response,
    };
    let tag = format!("\"{}\"", archive.id);
    let text = |name: header::HeaderName| headers.get(name).and_then(|value| value.to_str().ok());
    // Of another file than the one it began with: all of this one.
    let same = text(header::IF_RANGE).is_none_or(|told| told == tag);
    let Ok(part) = part_asked(text(header::RANGE).filter(|_| same), archive.size) else {
        let mut answer = error(416, "range_invalid");
        if let Ok(size) = HeaderValue::from_str(&format!("bytes */{}", archive.size)) {
            answer.headers_mut().insert(header::CONTENT_RANGE, size);
        }
        return answer;
    };
    if method == Method::GET && part.is_none_or(|(first, _)| first == 0) {
        app.audit.write(&line(
            "Download of a file prepared",
            &name_of(&app, &id),
            &archive.snapshot,
            &archive.path,
            &archive.archive,
            &headers,
        ));
    }
    let (first, last) = part.unwrap_or((0, archive.size.saturating_sub(1)));
    let count = if archive.size == 0 { 0 } else { last - first + 1 };
    let mut file = tokio::fs::File::from_std(file);
    if first > 0 && file.seek(SeekFrom::Start(first)).await.is_err() {
        return error(500, "internal_error");
    }
    let (plain, name) = download_name(&archive.path, &archive.archive);
    let named = format!(
        "attachment; filename=\"{plain}\"; filename*=UTF-8''{}",
        utf8_percent_encode(&name, NON_ALPHANUMERIC)
    );
    let mut told = vec![
        (header::CONTENT_TYPE, "application/octet-stream".to_string()),
        (header::CONTENT_DISPOSITION, named),
        (header::CONTENT_LENGTH, count.to_string()),
        (header::ACCEPT_RANGES, "bytes".to_string()),
        (header::ETAG, tag),
    ];
    if part.is_some() {
        told.push((header::CONTENT_RANGE, format!("bytes {first}-{last}/{}", archive.size)));
    }
    let body = futures_util::stream::unfold((file, count), |(mut file, left)| async move {
        if left == 0 {
            return None;
        }
        let mut chunk = vec![0u8; DOWNLOAD_CHUNK.min(usize::try_from(left).unwrap_or(DOWNLOAD_CHUNK))];
        match file.read(&mut chunk).await {
            // Shorter than it was: the connection breaks, and nobody takes it for whole.
            Ok(0) => Some((Err(std::io::Error::other("the file is cut short")), (file, 0))),
            Ok(read) => {
                chunk.truncate(read);
                Some((Ok(Bytes::from(chunk)), (file, left - read as u64)))
            }
            Err(err) => Some((Err(err), (file, 0))),
        }
    });
    let mut answer = Response::new(Body::from_stream(body));
    if part.is_some() {
        *answer.status_mut() = StatusCode::PARTIAL_CONTENT;
    }
    for (name, value) in told {
        if let Ok(value) = HeaderValue::from_str(&value) {
            answer.headers_mut().insert(name, value);
        }
    }
    answer
}

// ---------------------------
//   delete_archive
// ---------------------------
/// Delete a file that is ready, now; or, by the number of its operation, stop preparing one.
pub(super) async fn delete_archive(
    State(app): State<App>,
    Path((id, one)): Path<(String, String)>,
    asked_by: HeaderMap,
) -> Response {
    let parts = &app.parts;
    let Some(archives) = parts.engine.archives().cloned() else {
        return error(404, "archive_gone");
    };
    let under_way = one.parse::<i64>().ok().and_then(|number| parts.engine.active(number));
    if let Some(op) = under_way.filter(|op| op.kind == ARCHIVE && op.repo == id) {
        parts.engine.cancel(op.id).await;
        return Json(json!({"stopped": op.id})).into_response();
    }
    let folder = [archives.folder().to_string_lossy().into_owned()];
    if let Err(silent) = heard_all(&folder, &folder).await {
        return silent;
    }
    let repo = id.clone();
    match blocking(move || archives.delete(&repo, &one)).await {
        Ok(Ok(Some(archive))) => {
            app.audit.write(&line(
                "Deleted, a file prepared for download",
                &name_of(&app, &id),
                &archive.snapshot,
                &archive.path,
                &archive.archive,
                &asked_by,
            ));
            Json(json!({})).into_response()
        }
        Ok(Ok(None)) => error(404, "archive_gone"),
        Ok(Err(err)) => {
            parts.logs.add(
                SOURCE_QUICKREST,
                &format!("ERROR: a file prepared for download cannot be deleted: {err}"),
            );
            error(500, "downloads_invalid")
        }
        Err(response) => response,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The part that a browser asks for, as RFC 9110 has it.
    #[test]
    fn the_part_asked() {
        for (range, part) in [
            (None, Ok(None)),
            (Some("bytes=0-"), Ok(Some((0, 99)))),
            (Some("bytes=40-"), Ok(Some((40, 99)))),
            (Some("bytes=40-49"), Ok(Some((40, 49)))),
            (Some("bytes=40-400"), Ok(Some((40, 99)))),
            (Some("bytes=-10"), Ok(Some((90, 99)))),
            (Some("bytes=-400"), Ok(Some((0, 99)))),
            (Some("bytes=99-"), Ok(Some((99, 99)))),
            (Some("bytes=100-"), Err(())),
            (Some("bytes=-0"), Err(())),
            // What is not understood, or is of several parts, is answered whole.
            (Some("bytes=5-2"), Ok(None)),
            (Some("bytes=a-b"), Ok(None)),
            (Some("bytes=-"), Ok(None)),
            (Some("bytes=0-1,5-6"), Ok(None)),
            (Some("lines=1-2"), Ok(None)),
        ] {
            assert_eq!(part_asked(range, 100), part, "{range:?}");
        }
        assert_eq!(part_asked(Some("bytes=0-"), 0), Err(()));
        assert_eq!(part_asked(None, 0), Ok(None));
    }
}
