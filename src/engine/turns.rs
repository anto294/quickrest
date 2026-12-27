//! The turns on a repository: who shares it, who has it alone, and who goes first.
//!
//! An operation that only adds or reads shares a repository, one that removes or rewrites has it alone; and
//! once one waits to have it alone, those that come after wait behind it, or its turn would never come. What
//! it waits for may last for days, as the first copy to a server far away: for as long nobody could look at a
//! snapshot nor have a file back, because of a check that has not begun. So what somebody waits for, a page
//! that reads or a restore, goes first: the operations that wait to have the repository alone step aside.
//! Not when all that they wait for is such reads, which end in some seconds: a script that reads again and
//! again, each time before the last one has ended, would keep a prune from ever being made.

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::time::Duration;

use tokio::sync::{OwnedRwLockReadGuard, OwnedRwLockWriteGuard, RwLock, watch};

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
    /// How many of those that share it last.
    lasting: Arc<AtomicUsize>,
    /// How many of them are downloads straight from the page.
    downloads: Arc<AtomicUsize>,
    /// The operation that has it alone, 0 when none has.
    holder: Arc<AtomicI64>,
}

/// A share of a repository, until it is dropped.
pub struct Shared {
    /// How many last, this one among them when it does.
    lasting: Arc<AtomicUsize>,
    /// Whether it lasts: an operation, a download. A page reads for some seconds.
    lasts: bool,
    /// How many downloads there are.
    downloads: Arc<AtomicUsize>,
    /// Whether it is one of them.
    is_download: bool,
    /// Let go after it.
    _lock: OwnedRwLockReadGuard<()>,
}

impl Shared {
    /// It lasts, for hours perhaps.
    #[must_use]
    pub fn that_lasts(mut self) -> Self {
        if !self.lasts {
            self.lasts = true;
            self.lasting.fetch_add(1, Ordering::SeqCst);
        }
        self
    }

    /// It is a download straight from the page: it lasts as long as whoever takes it does.
    #[must_use]
    pub fn of_a_download(self) -> Self {
        let mut shared = self.that_lasts();
        if !shared.is_download {
            shared.is_download = true;
            shared.downloads.fetch_add(1, Ordering::SeqCst);
        }
        shared
    }
}

impl Drop for Shared {
    /// One less.
    fn drop(&mut self) {
        if self.lasts {
            self.lasting.fetch_sub(1, Ordering::SeqCst);
        }
        if self.is_download {
            self.downloads.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

/// A repository that an operation has alone, until it is dropped.
pub struct Exclusive {
    /// Whose it is, for who asks (Turns::holder).
    holder: Arc<AtomicI64>,
    /// Let go after it.
    _lock: OwnedRwLockWriteGuard<()>,
}

impl Drop for Exclusive {
    /// Nobody has it alone any more.
    fn drop(&mut self) {
        self.holder.store(0, Ordering::SeqCst);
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
            lasting: Arc::default(),
            downloads: Arc::default(),
            holder: Arc::default(),
        }
    }
}

impl Turns {
    /// A share, with its lock.
    fn shared(&self, lock: OwnedRwLockReadGuard<()>) -> Shared {
        Shared {
            lasting: Arc::clone(&self.lasting),
            lasts: false,
            downloads: Arc::clone(&self.downloads),
            is_download: false,
            _lock: lock,
        }
    }

    /// Whether somebody downloads from it now, straight from the page.
    pub fn is_downloaded(&self) -> bool {
        self.downloads.load(Ordering::SeqCst) > 0
    }

    /// Share it, in turn, for an operation.
    pub async fn share(&self) -> Shared {
        self.shared(Arc::clone(&self.lock).read_owned().await).that_lasts()
    }

    /// Share it before those that wait to have it alone, for what somebody waits for; one that has it alone
    /// already is waited for.
    pub async fn share_first(&self) -> Shared {
        let turn = || Arc::clone(&self.lock).read_owned();
        if let Ok(lock) = tokio::time::timeout(IN_TURN, turn()).await {
            return self.shared(lock);
        }
        self.first.send_modify(|count| *count += 1);
        let _first = First(&self.first);
        self.shared(turn().await)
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
                    if self.lasting.load(Ordering::SeqCst) > 0 {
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
        Some(self.shared(lock).that_lasts())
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
            _lock: lock,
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
