//! Folders of a repository that are there twice.
//!
//! Google Drive lets two folders with one name be in the same place, as do MEGA and Gofile. When it makes one and the answer is
//! lost on the way, rclone asks for it again, and there are two of `data/4f`, each with some of the packs. rclone goes to a
//! folder by its path, and comes to one of them alone. So a restore did not find what was all there, and a check, which lists
//! every folder, was well: with a repair after it, as restic says it is done, the packs of the other one are lost.
//!
//! So where a storage allows it the folders are looked at before an operation uses the repository, and those that are there
//! twice are put together: rclone moves what is in one into the other, in the cloud, and nothing is read or sent.

use tokio_util::sync::CancellationToken;

use super::{ARCHIVE, Arc, BACKUP, CHECK, Engine, OpError, OpResult, Operation, PRUNE, RESTORE, VERIFY};
use super::{Redactor, SOURCE_QUICKREST, SOURCE_RCLONE};
use crate::config::Remote;
use crate::rclone::{self, Rclone};

/// The operations that need all that the repository has. A maintenance is of a storage where nothing is moved from here.
const USES: [&str; 6] = [CHECK, RESTORE, BACKUP, PRUNE, VERIFY, ARCHIVE];
/// How many of them, from the first, a storage is looked at for where each look is one more sign-in: MEGA does not like many.
const USES_ELSEWHERE: usize = 2;
/// How many of the folders are named in the log.
const NAMED: usize = 5;

// ---------------------------
//   Place
// ---------------------------
/// The folder of a repository on a storage that allows two folders with one name.
struct Place {
    /// The rclone.
    rclone: Arc<Rclone>,
    /// The storage, as rclone has it.
    remote: Remote,
    /// The folder.
    path: String,
}

impl Engine {
    /// The folder of a repository in a storage that allows two folders with one name; None in any other, and in one where
    /// nothing is to be deleted from here.
    fn allows_twins(&self, storage: &str, path: &str) -> Option<Place> {
        let config = self.store.config();
        let storage = config.storage(storage).filter(|storage| !storage.append_only)?;
        let remote = config
            .remote(&storage.id)
            .filter(|remote| rclone::allows_twins(&remote.kind))?;
        Some(Place {
            rclone: Arc::clone(&self.sources.get()?.0),
            remote: remote.clone(),
            path: path.to_string(),
        })
    }

    /// Put together some folders that are there twice, each step told to log with its source. What goes wrong with it is told
    /// too, and all is then as it was: only a cancel is an error.
    async fn put_together(
        &self,
        place: &Place,
        twins: &[String],
        cancel: &CancellationToken,
        log: &(dyn Fn(&str, &str) + Send + Sync),
    ) -> OpResult<()> {
        let named = twins.iter().take(NAMED).cloned().collect::<Vec<_>>().join(", ");
        let more = match twins.len().saturating_sub(NAMED) {
            0 => String::new(),
            more => format!(" and {more} more"),
        };
        let text = format!("There are two folders with the same name in the storage, for each of these: {named}{more}");
        log(&text, SOURCE_QUICKREST);
        let remote = &place.remote;
        match place.rclone.join_twins(remote, &place.path, cancel).await {
            Ok(()) => log("What was in both is in one now", SOURCE_QUICKREST),
            Err(err) if err.code == "cancelled" => return Err(OpError::Cancelled),
            Err(err) => {
                let secrets = self.store.vault().storage_secrets(&remote.id, &remote.secret_names);
                let words = Redactor::new(secrets.into_values()).apply(&err.text);
                log(&format!("They could not be put together: {words}"), SOURCE_RCLONE);
            }
        }
        Ok(())
    }

    /// Put together the folders of a repository that are there twice, before an operation uses it. What goes wrong stops
    /// nothing, and is in the log. Of a repository that is not there, or a storage that does not answer, the operation itself
    /// tells.
    pub(super) async fn join_twins(&self, op: &Operation) -> OpResult<()> {
        let place = self.store.config().repo(&op.repo).and_then(|repo| {
            let path = repo.url.strip_prefix(&format!("rclone:{}:", repo.storage))?;
            self.allows_twins(&repo.storage, path)
        });
        let Some(place) = place else { return Ok(()) };
        let often = place.remote.kind == "drive";
        if !USES[..if often { USES.len() } else { USES_ELSEWHERE }].contains(&op.kind.as_str()) {
            return Ok(());
        }
        let twins = tokio::select! {
            twins = place.rclone.twins(&place.remote, &place.path) => twins.unwrap_or_default(),
            () = op.cancel.cancelled() => return Err(OpError::Cancelled),
        };
        if twins.is_empty() {
            return Ok(());
        }
        let _alone = self.exclusive(op, &op.repo).await?;
        op.phase("joins");
        let log = |text: &str, source: &str| self.log(op, text, source);
        self.put_together(&place, &twins, &op.cancel, &log).await?;
        op.phase("");
        Ok(())
    }

    /// The same in a repository that no plan has, as when a lost machine comes back and does not find in it what it looks for:
    /// whether there were any.
    pub async fn join_twins_in(&self, storage: &str, path: &str, cancel: &CancellationToken) -> bool {
        let Some(place) = self.allows_twins(storage, path) else {
            return false;
        };
        let twins = place.rclone.twins(&place.remote, path).await.unwrap_or_default();
        let log = |text: &str, source: &str| self.logs.add(source, text);
        !twins.is_empty() && self.put_together(&place, &twins, cancel, &log).await.is_ok()
    }
}
