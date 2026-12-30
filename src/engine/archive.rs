//! A file prepared for download (archives.rs): a folder of a snapshot as a zip or a tar, or a file of it,
//! written on this machine, to be taken from the page later.

use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

use super::{
    ARCHIVE, Arc, DUMP, Duration, EXIT_OK, Engine, MAX_RESUMES, Map, NOTIFY, OpError, OpResult, Operation, RESUME, Record,
    SOURCE_QUICKREST, Signal, Target, Value, history, json, lock, paths, snapshot_id,
};
use crate::alive;
use crate::archives::{Archive, Archives, Part};
use crate::config::latest_filter;
use crate::restic::{NOT_IN_SNAPSHOT, Reading, code_of};
use crate::restoring;
use crate::text::size as shown;

/// The room that is left on the disk of the archives, in bytes: QuickRest's own files may be there, and
/// the history that cannot be written stops the backups.
const RESERVE: u64 = if cfg!(test) { 1024 } else { 512 * 1024 * 1024 };
/// What an archive has for each file beside what is in it, in bytes: its name, its times, what fills a block.
const EACH: u64 = 1024;
/// Read at once from restic, in bytes.
const CHUNK: usize = 256 * 1024;
/// How often the page is told how far it is, and the room is looked at.
const LOOK: Duration = Duration::from_millis(if cfg!(test) { 20 } else { 500 });

/// What is to be prepared.
struct Asked {
    /// The snapshot.
    snapshot: String,
    /// The path in it.
    path: String,
    /// "zip", "tar", or "" for a file as it is.
    archive: String,
    /// Who asked for it.
    by: String,
    /// Whether it is to be notified once it is ready, though the settings notify only what goes wrong.
    notify: bool,
}

/// How much there is in a path of a snapshot.
struct Amount {
    /// Whether it is a folder.
    folder: bool,
    /// How many files and folders.
    files: u64,
    /// Their bytes.
    bytes: u64,
}

impl Engine {
    /// Let files be prepared for download, in a folder.
    pub fn set_archives(&self, archives: Arc<Archives>) {
        let _ = self.archives.set(archives);
    }

    /// Those that are ready; None when there is no folder for them.
    pub fn archives(&self) -> Option<&Arc<Archives>> {
        self.archives.get()
    }

    /// Prepare a folder of a snapshot as a zip or a tar, or a file of it. One at a time on this machine: what
    /// each takes of the disk is known when the next one looks for room.
    pub(super) async fn archive(&self, op: &Operation) -> OpResult<()> {
        let archives = Arc::clone(self.archives().ok_or_else(|| OpError::failed("downloads_invalid", ""))?);
        let params = lock(&op.params).clone();
        let text = |name: &str| params.get(name).and_then(Value::as_str).unwrap_or_default().to_string();
        let mut asked = Asked {
            snapshot: snapshot_id(Some(&text("snapshot"))).ok_or_else(|| OpError::failed("snapshot_invalid", ""))?,
            path: text("path"),
            archive: text("archive"),
            by: text("by"),
            notify: params[NOTIFY] == true,
        };
        // For the page to say what it is, from now on, and for the next start to ask for it again.
        op.summary(|s| {
            s.insert("path".into(), json!(asked.path));
            if !asked.archive.is_empty() {
                s.insert("archive".into(), json!(asked.archive));
            }
            s.insert("snapshot_id".into(), json!(asked.snapshot));
            s.insert("by".into(), json!(asked.by));
            if asked.notify {
                s.insert(NOTIFY.into(), json!(true));
            }
        });
        if let (Some(resumes), Some(from)) = (params.get("resumes"), params.get("resumed_from")) {
            op.summary(|s| {
                s.insert("resumes".into(), resumes.clone());
                s.insert("resumed_from".into(), from.clone());
            });
            let words = format!("Preparing again the file of #{from}, interrupted by a stop");
            self.log(op, &words, SOURCE_QUICKREST);
        }
        // Written down now, while it may wait for hours: the next start knows what to prepare, and how many times
        // it was tried, whatever happens to this machine.
        self.record(op).await;
        let (repo, mut target) = self.repo(op, &op.repo).await?;
        let _turn = if let Ok(turn) = archives.turn.try_lock() {
            turn
        } else {
            op.phase("waits_archive");
            let turn = tokio::select! {
                turn = archives.turn.lock() => turn,
                () = op.cancel.cancelled() => return Err(OpError::Cancelled),
            };
            op.phase("");
            turn
        };
        let _shared = self.reads_first(op, &repo.id, &mut target).await?;
        let target = self.with_key_now(&target, &repo.id);
        self.start(op);
        op.phase("counts");
        let amount = self.amount(op, &target, &repo.plan, &mut asked).await?;
        op.summary(|s| {
            s.insert("snapshot_id".into(), json!(asked.snapshot));
        });
        if amount.folder == asked.archive.is_empty() {
            return Err(OpError::failed("archive_invalid", ""));
        }
        let hours = self.store.config().settings.archive_hours;
        let wanted = Archive {
            id: String::new(),
            repo: repo.id.clone(),
            snapshot: asked.snapshot.clone(),
            path: asked.path.clone(),
            archive: asked.archive.clone(),
            size: 0,
            made: history::now(),
            by: asked.by.clone(),
        };
        let folder = [archives.folder().to_string_lossy().into_owned()];
        self.reach(op, &folder, &folder).await?;
        let (has, same) = (Arc::clone(&archives), wanted.clone());
        let ready = tokio::task::spawn_blocking(move || has.again(&same)).await;
        if let Ok(Some(one)) = ready {
            is_ready(op, &one);
            let words = format!("Ready already, {}: it is deleted in {hours} hours from now", shown(one.size));
            self.log(op, &words, SOURCE_QUICKREST);
            return Ok(());
        }
        let room = Arc::clone(&archives);
        let made = tokio::task::spawn_blocking(move || (room.begin(), paths::free_space(room.folder()))).await;
        let (part, free) = made.map_err(|err| OpError::failed("internal_error", &err.to_string()))?;
        let mut part = part.map_err(|err| OpError::failed(err.code, &err.path))?;
        let needs = amount.bytes + amount.files * EACH;
        if free.is_some_and(|free| free < needs + RESERVE) {
            let words = format!(
                "{} are needed, and {} are free",
                shown(needs + RESERVE),
                shown(free.unwrap_or(0))
            );
            return Err(OpError::failed("archive_no_room", &words));
        }
        op.phase("archive");
        let works = op.works_in(folder.to_vec());
        let size = self
            .write_out(op, &target, &repo.plan, &asked, &mut part, archives.folder(), amount.bytes)
            .await;
        drop(works);
        let size = match size {
            Ok(size) => size,
            Err(err) => {
                // What there is of its file goes; not waited for where nobody answers any more.
                let gone = tokio::task::spawn_blocking(move || drop(part));
                let _ = tokio::time::timeout(alive::BRIEF, gone).await;
                return Err(err);
            }
        };
        let archive = Archive {
            id: part.id.clone(),
            size,
            made: history::now(),
            ..wanted
        };
        let (keeps, one) = (Arc::clone(&archives), archive.clone());
        let kept = tokio::task::spawn_blocking(move || keeps.keep(&part, one)).await;
        kept.map_err(|err| err.to_string())
            .and_then(|kept| kept.map_err(|err| err.to_string()))
            .map_err(|err| OpError::failed("downloads_invalid", &err))?;
        is_ready(op, &archive);
        self.log(
            op,
            &format!("Ready to download, {}: it is deleted in {hours} hours", shown(size)),
            SOURCE_QUICKREST,
        );
        Ok(())
    }

    /// At the start: a file that was being prepared when QuickRest stopped is prepared again, from its beginning, as
    /// it was asked. Not one that was asked for longer ago than a file is kept, nor of a repository that is gone;
    /// nor one that was stopped too many times, which is what is answered: who waits for it is to be told.
    pub(super) async fn prepare_again(self: &Arc<Self>, old: &Record) -> bool {
        let told = |key: &str| old.row.summary.as_ref().and_then(|summary| summary.get(key));
        let text = |key: &str| told(key).and_then(Value::as_str).unwrap_or_default();
        let (config, repo) = (self.store.config(), old.row.repo.as_deref().unwrap_or_default());
        #[allow(clippy::cast_precision_loss)]
        let kept = config.settings.archive_hours as f64 * 3600.0;
        if config.repo(repo).is_none() || text("path").is_empty() || history::now() - old.row.queued > kept {
            return false;
        }
        let resumes = told("resumes").and_then(Value::as_u64).unwrap_or(0) + 1;
        let said = if resumes > MAX_RESUMES {
            format!("#{} was stopped {resumes} times: the file is not prepared again", old.id)
        } else {
            let params = json!({
                "snapshot": text("snapshot_id"), "path": text("path"), "archive": text("archive"), "by": text("by"),
                NOTIFY: told(NOTIFY) == Some(&json!(true)), "resumes": resumes, "resumed_from": old.id,
            });
            match self.submit(ARCHIVE, repo, None, RESUME, params).await {
                Ok(op) => format!("#{} queued again as #{}", old.id, op.id),
                Err(err) => format!("#{} cannot be queued again: {err:?}", old.id),
            }
        };
        self.logs.add(SOURCE_QUICKREST, &said);
        resumes > MAX_RESUMES
    }

    /// How much there is in the path asked for: a file by its size, a folder by what a restore of it would
    /// write. Neither reads the files themselves. "latest" becomes the snapshot that it is now: a backup may
    /// make another one before this is over.
    async fn amount(&self, op: &Operation, target: &Target, plan: &str, asked: &mut Asked) -> OpResult<Amount> {
        let (mut found, mut which) = (None, None);
        let mut args = vec!["ls".to_string(), "--json".into()];
        args.extend(latest_filter(&asked.snapshot, plan));
        args.extend(["--".to_string(), asked.snapshot.clone(), asked.path.clone()]);
        let mut on_json = |line: &Value| {
            if which.is_none() && line["struct_type"] == "snapshot" {
                which = snapshot_id(line["id"].as_str());
            }
            if found.is_none() && line["path"] == asked.path.as_str() {
                found = Some((line["type"] == "dir", line["size"].as_u64().unwrap_or(0)));
            }
        };
        let outcome = self
            .restic
            .run(target, &args, Some(&mut on_json), None, None, false, &op.cancel)
            .await?;
        if outcome.exit_code != EXIT_OK {
            return Err(OpError::failed(&outcome.code("restic_failed"), &outcome.error_text()));
        }
        if let Some(id) = which {
            asked.snapshot = id;
        }
        let top = asked.path == "/";
        match found {
            Some((false, bytes)) => {
                return Ok(Amount {
                    folder: false,
                    files: 1,
                    bytes,
                });
            }
            None if !top && restoring::untold(&asked.path) => return Err(OpError::failed("name_untold", "")),
            None if !top => return Err(OpError::failed("path_missing", &asked.path)),
            _ => {}
        }
        let folder = if top {
            asked.snapshot.clone()
        } else {
            format!("{}:{}", asked.snapshot, asked.path)
        };
        // Nothing is written by a dry run: a place that is not there.
        let mut args = vec!["restore".to_string(), "--json".into(), "--dry-run".into()];
        args.push("--target=/nonexistent/quickrest".into());
        args.extend(latest_filter(&asked.snapshot, plan));
        args.extend(["--".to_string(), folder]);
        let mut amount = Amount {
            folder: true,
            files: 0,
            bytes: 0,
        };
        let mut on_json = |line: &Value| {
            if line["message_type"] == "summary" {
                amount.files = line["total_files"].as_u64().unwrap_or(0);
                amount.bytes = line["total_bytes"].as_u64().unwrap_or(0);
            }
        };
        let outcome = self
            .restic
            .run(target, &args, Some(&mut on_json), None, None, false, &op.cancel)
            .await?;
        if outcome.exit_code != EXIT_OK {
            return Err(OpError::failed(&outcome.code("restic_failed"), &outcome.error_text()));
        }
        Ok(amount)
    }

    /// Write what restic dumps to a part, telling how far it is of the bytes that there are in what was asked for:
    /// the bytes written.
    #[allow(clippy::too_many_arguments)]
    async fn write_out(
        &self,
        op: &Operation,
        target: &Target,
        plan: &str,
        asked: &Asked,
        part: &mut Part,
        folder: &std::path::Path,
        bytes: u64,
    ) -> OpResult<u64> {
        let mut args = DUMP.map(String::from).to_vec();
        if !asked.archive.is_empty() {
            args.push(format!("--archive={}", asked.archive));
        }
        args.extend(latest_filter(&asked.snapshot, plan));
        args.extend(["--".to_string(), asked.snapshot.clone(), asked.path.clone()]);
        let no_room = || OpError::failed("archive_no_room", "the disk filled up while it was written");
        let failed = |err: std::io::Error| match err.kind() {
            std::io::ErrorKind::StorageFull | std::io::ErrorKind::QuotaExceeded => no_room(),
            _ => OpError::failed("downloads_invalid", &err.to_string()),
        };
        let zip = asked.archive == "zip";
        op.progress(told(0, bytes, zip, Duration::ZERO));
        let Reading {
            mut running,
            mut stdout,
            said,
            redact,
        } = self.restic.read(target, &args, &op.cancel).await?;
        let mut file = tokio::fs::File::from_std(part.file.take().ok_or_else(|| OpError::failed("internal_error", ""))?);
        let mut chunk = vec![0u8; CHUNK];
        let (mut written, began, mut looked) = (0u64, std::time::Instant::now(), std::time::Instant::now());
        let ended = loop {
            let read = tokio::select! {
                read = stdout.read(&mut chunk) => read,
                () = op.cancel.cancelled() => break Err(OpError::Cancelled),
            };
            let count = match read {
                Ok(0) => break Ok(()),
                Ok(count) => count,
                Err(err) => break Err(OpError::failed("restic_failed", &err.to_string())),
            };
            let wrote = tokio::select! {
                wrote = file.write_all(&chunk[..count]) => wrote,
                () = op.cancel.cancelled() => break Err(OpError::Cancelled),
            };
            if let Err(err) = wrote {
                break Err(failed(err));
            }
            written += count as u64;
            if looked.elapsed() < LOOK {
                continue;
            }
            looked = std::time::Instant::now();
            op.progress(told(written, bytes, zip, began.elapsed()));
            // What another program writes there meanwhile counts too.
            let room = folder.to_path_buf();
            let free = tokio::select! {
                free = tokio::task::spawn_blocking(move || paths::free_space(&room)) => free.ok().flatten(),
                () = op.cancel.cancelled() => break Err(OpError::Cancelled),
            };
            if free.is_some_and(|free| free < RESERVE / 2) {
                break Err(no_room());
            }
        };
        if let Err(err) = ended {
            // To close it may wait for the server of a share.
            tokio::task::spawn_blocking(move || drop(file));
            running.stop(Signal::SIGINT).await;
            return Err(err);
        }
        file.flush().await.map_err(failed)?;
        let status = running
            .wait()
            .await
            .map_err(|err| OpError::failed("restic_failed", &err.to_string()))?;
        if status.success() {
            return Ok(written);
        }
        let text = redact.apply(&String::from_utf8_lossy(&said.await.unwrap_or_default()));
        if restoring::untold(&asked.path) && text.contains(NOT_IN_SNAPSHOT) {
            return Err(OpError::failed("name_untold", ""));
        }
        let code = code_of(status.code().unwrap_or(-1), &text, "restic_failed");
        Err(OpError::failed(&code, text.trim()))
    }
}

// ---------------------------
//   is_ready
// ---------------------------
/// Tell in the operation's summary which one is ready, and its size.
fn is_ready(op: &Operation, one: &Archive) {
    op.summary(|s| {
        s.insert("ready".into(), json!(one.id));
        s.insert("size".into(), json!(one.size));
    });
}

// ---------------------------
//   told
// ---------------------------
/// How far it is, for the page: the bytes written, of those that there are in what was asked for. How large a zip
/// will be is not known before it is made: of it, only what goes in it is told.
#[allow(clippy::cast_precision_loss)]
fn told(written: u64, bytes: u64, zip: bool, since: Duration) -> Map<String, Value> {
    let mut progress = Map::new();
    progress.insert("bytes_done".into(), json!(written));
    progress.insert("seconds_elapsed".into(), json!(since.as_secs()));
    if zip {
        progress.insert("from_bytes".into(), json!(bytes));
    } else if bytes > 0 {
        // A tar is a little more than what is in it.
        let done = (written as f64 / bytes as f64).min(1.0);
        progress.insert("total_bytes".into(), json!(bytes.max(written)));
        progress.insert("percent_done".into(), json!(done));
        if done > 0.0 {
            let left = since.as_secs_f64() * (1.0 - done) / done;
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            progress.insert("seconds_remaining".into(), json!(left as u64));
        }
    }
    progress
}
