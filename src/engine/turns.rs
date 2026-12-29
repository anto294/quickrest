//! The turns on a repository: who shares it, who has it alone, and who goes first.
//!
//! An operation that only adds or reads shares a repository, one that removes or rewrites has it alone; and
//! once one waits to have it alone, those that come after wait behind it, or its turn would never come. What
//! it waits for may last for days, as the first copy to a server far away: for as long nobody could look at a
//! snapshot nor have a file back, because of a check that has not begun. So what somebody waits for, a page
//! that reads or a restore, goes first: the operations that wait to have the repository alone step aside.
//! Not when all that they wait for is such reads, which end in some seconds: a script that reads again and
//! again, each time before the last one has ended, would keep a prune from ever being made.
//!
//! While somebody takes files out of it (a restore, a download) the operations that share it go before those
//! too: a download may be left halfway in a browser for days, and the backups would stand behind a prune that
//! waits for its end.
//!
//! A check has a repository alone, for hours when it reads all of the data, and writes nothing there: whatever
//! only reads goes on beside it (Exclusive::lets_read). restic would not let it, for a check locks the
//! repository for itself; so it goes without a lock, which that of the check makes good, since nobody else can
//! remove anything meanwhile. When the check is over they share the repository as any other, and who waits to
//! have it alone waits for them.

use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::{OwnedRwLockReadGuard, OwnedRwLockWriteGuard, RwLock, watch};

use crate::procs::lock;

/// How long who goes first waits in its turn before: most of what it finds there ends in a moment.
const IN_TURN: Duration = Duration::from_millis(if cfg!(test) { 100 } else { 1000 });

// ---------------------------
//   Turns
// ---------------------------
/// The lock of a repository.
pub struct Turns {
    /// Shared or held alone, in the order in which they ask.
    pub(super) lock: Arc<RwLock<()>>,
    /// How many wait that go first.
    first: watch::Sender<usize>,
    /// Who shares it.
    counts: Arc<Counts>,
    /// The operation that has it alone, 0 when none has.
    holder: Arc<AtomicI64>,
    /// Who reads beside a check.
    beside: Arc<Beside>,
}

/// How many share a repository, but for the pages that read for some seconds.
#[derive(Default)]
struct Counts {
    /// Those that last: an operation, a download.
    lasting: AtomicUsize,
    /// Of these, those that somebody waits for: a restore, a file that is prepared, a download.
    taking: AtomicUsize,
    /// Of these, the downloads straight from the page.
    downloads: AtomicUsize,
}

/// Those that read a repository beside an operation that has it alone and writes nothing.
struct Beside {
    /// Whether there is such an operation now.
    open: watch::Sender<bool>,
    /// Who reads.
    readers: Mutex<Readers>,
}

/// Those that began beside such an operation.
#[derive(Default)]
struct Readers {
    /// How many there are.
    count: usize,
    /// Their share of the repository, one for all, once that operation is over.
    share: Option<OwnedRwLockReadGuard<()>>,
}

impl Default for Beside {
    /// Of a repository that nobody uses.
    fn default() -> Self {
        Self {
            open: watch::channel(false).0,
            readers: Mutex::default(),
        }
    }
}

impl Beside {
    /// Read beside the operation that has the repository now, when it lets one.
    fn enter(self: &Arc<Self>) -> Option<Reader> {
        let mut readers = lock(&self.readers);
        // Under the same lock as its end.
        self.open.borrow().then(|| {
            readers.count += 1;
            Reader(Arc::clone(self))
        })
    }
}

/// One of them, until it is dropped.
struct Reader(Arc<Beside>);

impl Drop for Reader {
    /// One less; the last one gives their share back.
    fn drop(&mut self) {
        let mut readers = lock(&self.0.readers);
        readers.count -= 1;
        if readers.count == 0 {
            readers.share = None;
        }
    }
}

/// How somebody shares a repository.
enum Share {
    /// By its lock.
    Lock { _lock: OwnedRwLockReadGuard<()> },
    /// Beside an operation that has it alone and writes nothing.
    Beside { _reader: Reader },
}

/// A share of a repository, until it is dropped.
pub struct Shared {
    /// Who shares it, this one among them when it lasts.
    counts: Arc<Counts>,
    /// Whether it went first: somebody waits for it.
    first: bool,
    /// Whether it lasts.
    lasts: bool,
    /// Whether it is a download straight from the page.
    is_download: bool,
    /// Let go after it.
    share: Share,
}

impl Shared {
    /// Whether it began beside a check: restic, which would wait for that, is to read without a lock.
    pub fn is_beside(&self) -> bool {
        matches!(self.share, Share::Beside { .. })
    }

    /// It lasts, for hours perhaps.
    #[must_use]
    pub fn that_lasts(mut self) -> Self {
        if !self.lasts {
            self.lasts = true;
            self.counts.lasting.fetch_add(1, Ordering::SeqCst);
            self.counts.taking.fetch_add(usize::from(self.first), Ordering::SeqCst);
        }
        self
    }

    /// It is a download straight from the page: it lasts as long as whoever takes it does.
    #[must_use]
    pub fn of_a_download(self) -> Self {
        let mut shared = self.that_lasts();
        if !shared.is_download {
            shared.is_download = true;
            shared.counts.downloads.fetch_add(1, Ordering::SeqCst);
        }
        shared
    }
}

impl Drop for Shared {
    /// One less.
    fn drop(&mut self) {
        if self.lasts {
            self.counts.lasting.fetch_sub(1, Ordering::SeqCst);
            self.counts.taking.fetch_sub(usize::from(self.first), Ordering::SeqCst);
        }
        if self.is_download {
            self.counts.downloads.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

/// A repository that an operation has alone, until it is dropped.
pub struct Exclusive {
    /// Whose it is, for who asks (Turns::holder).
    holder: Arc<AtomicI64>,
    /// Who reads beside it.
    beside: Arc<Beside>,
    /// Let go after it; none only while it is dropped.
    lock: Option<OwnedRwLockWriteGuard<()>>,
}

impl Exclusive {
    /// It writes nothing there: from now on others may read beside it.
    pub fn lets_read(&self) {
        let _readers = lock(&self.beside.readers);
        self.beside.open.send_replace(true);
    }
}

impl Drop for Exclusive {
    /// Nobody has it alone any more. Those that began to read beside it share it from now on, with nobody in
    /// between who could have it alone.
    fn drop(&mut self) {
        self.holder.store(0, Ordering::SeqCst);
        let mut readers = lock(&self.beside.readers);
        self.beside.open.send_replace(false);
        let alone = self.lock.take();
        if readers.count > 0 {
            readers.share = alone.map(OwnedRwLockWriteGuard::downgrade);
        }
    }
}

/// One that goes first, for as long as it waits.
struct First<'a>(&'a watch::Sender<usize>);

impl Drop for First<'_> {
    /// It has its turn, or gave it up.
    fn drop(&mut self) {
        self.0.send_modify(|count| *count -= 1);
    }
}

// ---------------------------
//   Turns impl
// ---------------------------
impl Default for Turns {
    /// Of a repository that nobody uses.
    fn default() -> Self {
        Self {
            lock: Arc::default(),
            first: watch::channel(0).0,
            counts: Arc::default(),
            holder: Arc::default(),
            beside: Arc::default(),
        }
    }
}

impl Turns {
    /// A share, with its lock; first when somebody waits for it.
    fn shared(&self, lock: OwnedRwLockReadGuard<()>, first: bool) -> Shared {
        self.shares(Share::Lock { _lock: lock }, first)
    }

    /// The same, however it shares it.
    fn shares(&self, share: Share, first: bool) -> Shared {
        Shared {
            counts: Arc::clone(&self.counts),
            first,
            lasts: false,
            is_download: false,
            share,
        }
    }

    /// Whether somebody downloads from it now, straight from the page.
    pub fn is_downloaded(&self) -> bool {
        self.counts.downloads.load(Ordering::SeqCst) > 0
    }

    /// Share it, for an operation: in turn, or before those that wait to have it alone while somebody takes files
    /// out of it, which is what they wait for.
    pub async fn share(&self) -> Shared {
        let lock = if self.counts.taking.load(Ordering::SeqCst) > 0 {
            self.lock_first().await
        } else {
            Arc::clone(&self.lock).read_owned().await
        };
        self.shared(lock, false).that_lasts()
    }

    /// Share it before those that wait to have it alone, for what somebody waits for; one that has it alone
    /// already is waited for.
    pub async fn share_first(&self) -> Shared {
        self.shared(self.lock_first().await, true)
    }

    /// The same, for what only reads: beside one that has it alone, when that writes nothing, also one that began
    /// while this waited.
    pub async fn read_first(&self) -> Shared {
        let mut open = self.beside.open.subscribe();
        loop {
            if let Some(reader) = self.beside.enter() {
                return self.shares(Share::Beside { _reader: reader }, true);
            }
            tokio::select! {
                lock = self.lock_first() => return self.shared(lock, true),
                _ = open.wait_for(|open| *open) => {}
            }
        }
    }

    /// The lock shared, before those that wait to have it alone.
    async fn lock_first(&self) -> OwnedRwLockReadGuard<()> {
        let turn = || Arc::clone(&self.lock).read_owned();
        if let Ok(lock) = tokio::time::timeout(IN_TURN, turn()).await {
            return lock;
        }
        self.first.send_modify(|count| *count += 1);
        let _first = First(&self.first);
        turn().await
    }

    /// Have it alone, for an operation, once nobody shares it; whoever goes first goes first, when what
    /// shares it lasts.
    pub async fn alone(&self, op: i64) -> Exclusive {
        let mut first = self.first.subscribe();
        loop {
            let _ = first.wait_for(|count| *count == 0).await;
            let someone = async {
                loop {
                    let _ = first.wait_for(|count| *count > 0).await;
                    if self.counts.lasting.load(Ordering::SeqCst) > 0 {
                        return;
                    }
                    let _ = first.changed().await;
                }
            };
            tokio::select! {
                lock = Arc::clone(&self.lock).write_owned() => return self.held(op, lock),
                () = someone => {}
            }
        }
    }

    /// Share it, for an operation, if it can be now, never before one that waits to have it alone.
    pub fn try_share(&self) -> Option<Shared> {
        let lock = Arc::clone(&self.lock).try_read_owned().ok()?;
        Some(self.shared(lock, false).that_lasts())
    }

    /// Have it alone, for an operation, if nobody uses it now.
    pub fn try_alone(&self, op: i64) -> Option<Exclusive> {
        let lock = Arc::clone(&self.lock).try_write_owned().ok()?;
        Some(self.held(op, lock))
    }

    /// It is of an operation now, that has its lock.
    fn held(&self, op: i64, lock: OwnedRwLockWriteGuard<()>) -> Exclusive {
        self.holder.store(op, Ordering::SeqCst);
        Exclusive {
            holder: Arc::clone(&self.holder),
            beside: Arc::clone(&self.beside),
            lock: Some(lock),
        }
    }

    /// The operation that has it alone now; one that waits to does not.
    pub fn holder(&self) -> Option<i64> {
        Some(self.holder.load(Ordering::SeqCst)).filter(|op| *op != 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::future::Future;

    /// Whether something ends in less than half a second.
    async fn soon<T>(what: impl Future<Output = T>) -> Option<T> {
        tokio::time::timeout(Duration::from_millis(500), what).await.ok()
    }

    /// While a long one shares it another waits to have it alone, and those that come after wait behind that
    /// one; what somebody waits for does not, and it has its turn all the same when the long one ends.
    #[tokio::test]
    async fn what_somebody_waits_for_goes_first() {
        let turns = Arc::new(Turns::default());
        let long = turns.share().await;
        let waits = |op: i64| {
            let turns = Arc::clone(&turns);
            tokio::spawn(async move { turns.alone(op).await })
        };
        let (check, prune) = (waits(7), waits(8));
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(soon(turns.share()).await.is_none() && turns.try_share().is_none());
        for _ in 0..3 {
            assert!(soon(turns.share_first()).await.is_some());
        }
        assert!(!check.is_finished() && !prune.is_finished() && turns.holder().is_none());
        // They are waiting again: one in its turn is behind them.
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(turns.try_share().is_none());
        drop(long);
        let alone = soon(async {
            tokio::select! { one = check => (one, 7), one = prune => (one, 8) }
        });
        let (one, holder) = alone.await.unwrap();
        assert_eq!(turns.holder(), Some(holder));
        // One that has it already is waited for, and is the next one no more.
        assert!(soon(turns.share_first()).await.is_none());
        drop(one);
        assert!(soon(turns.share_first()).await.is_some());
    }

    /// While somebody takes files out of it, for as long as they like, the operations that share it go on, and do
    /// not wait behind one that waits to have it alone. Once that is over they wait their turn again.
    #[tokio::test]
    async fn a_download_left_halfway_stops_no_backup() {
        let turns = Arc::new(Turns::default());
        let download = turns.share_first().await.of_a_download();
        let prune = {
            let turns = Arc::clone(&turns);
            tokio::spawn(async move { turns.alone(5).await })
        };
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(turns.try_share().is_none(), "it is behind the prune");
        let backup = soon(turns.share()).await.expect("it goes before the prune");
        assert!(soon(turns.share()).await.is_some() && !prune.is_finished());
        drop(download);
        // Not for what that backup shares, or a prune would never be made where there is always one.
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(soon(turns.share()).await.is_none());
        drop(backup);
        let alone = soon(prune).await.expect("its turn has come").unwrap();
        assert_eq!(turns.holder(), Some(5));
        drop(alone);
        assert!(soon(turns.share()).await.is_some());
    }

    /// Beside a check others read, also those that waited when it began; whoever writes waits for it. When it is over
    /// they share the repository as any other: a prune waits for the last of them, and a backup does not.
    #[tokio::test]
    async fn beside_a_check_others_read() {
        let turns = Arc::new(Turns::default());
        let check = turns.alone(1).await;
        let waits = {
            let turns = Arc::clone(&turns);
            tokio::spawn(async move { turns.read_first().await })
        };
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(!waits.is_finished(), "a prune lets nobody in");
        check.lets_read();
        let first = soon(waits).await.expect("it is let in").unwrap();
        let second = soon(turns.read_first()).await.expect("so is another one").of_a_download();
        assert!(first.is_beside() && second.is_beside() && turns.is_downloaded());
        assert!(
            turns.try_share().is_none() && soon(turns.share_first()).await.is_none(),
            "a backup writes"
        );
        drop(first);
        drop(check);
        assert_eq!(turns.holder(), None);
        let prune = {
            let turns = Arc::clone(&turns);
            tokio::spawn(async move { turns.alone(2).await })
        };
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!prune.is_finished(), "one still reads");
        let backup = soon(turns.share()).await.expect("nobody has it alone any more");
        let third = soon(turns.read_first()).await.unwrap();
        assert!(!backup.is_beside() && !third.is_beside());
        drop((backup, third));
        assert!(!prune.is_finished() && turns.is_downloaded());
        drop(second);
        let prune = soon(prune).await.expect("its turn has come").unwrap();
        assert!(!turns.is_downloaded() && soon(turns.read_first()).await.is_none());
        drop(prune);
        // A check with nobody beside it lets go of it as any other.
        let check = turns.try_alone(3).unwrap();
        check.lets_read();
        drop(check);
        assert!(turns.try_alone(4).is_some());
    }

    /// Reads that follow each other, each begun before the one before it ends, do not keep the turn from who
    /// waits to have it alone, however long each is; one that lasts among them, as a download, does.
    #[tokio::test]
    async fn reads_do_not_keep_the_turn() {
        let turns = Arc::new(Turns::default());
        let download = turns.share_first().await.that_lasts();
        let waits = {
            let turns = Arc::clone(&turns);
            tokio::spawn(async move { turns.alone(3).await })
        };
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(soon(turns.share_first()).await.is_some() && !waits.is_finished());
        drop(download);
        assert!(soon(waits).await.is_some());
        // None that lasts is there any more.
        let reads = (0..12).map(|at| {
            let turns = Arc::clone(&turns);
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(100 * at)).await;
                let _shared = turns.share_first().await;
                tokio::time::sleep(Duration::from_millis(300)).await;
            })
        });
        let reads: Vec<_> = reads.collect();
        tokio::time::sleep(Duration::from_millis(250)).await;
        assert!(soon(turns.alone(1)).await.is_some());
        assert!(!reads.last().unwrap().is_finished());
        for read in reads {
            read.await.unwrap();
        }
        let alone = turns.try_alone(2);
        assert_eq!((alone.is_some(), turns.holder()), (true, Some(2)));
        drop(alone);
        assert_eq!(turns.holder(), None);
    }
}
