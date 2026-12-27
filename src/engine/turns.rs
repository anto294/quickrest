//! The turns on a repository: who shares it, who has it alone, and who goes first.
//!
//! An operation that only adds or reads shares a repository, one that removes or rewrites has it alone; and
//! once one waits to have it alone, those that come after wait behind it, or its turn would never come. What
//! it waits for may last for days, as the first copy to a server far away: for as long nobody could look at a
//! snapshot nor have a file back, because of a check that has not begun. So what somebody waits for, a page
//! that reads or a restore, goes first: the operations that wait to have the repository alone step aside.

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;

use tokio::sync::{RwLock, watch};

use super::{Exclusive, Shared};

/// How long who goes first waits in its turn before: pages that read one after the other, a second each,
/// would otherwise keep the turn from who waits to have the repository alone.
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
    /// The operation that had it alone last.
    holder: AtomicI64,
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
            holder: AtomicI64::new(0),
        }
    }
}

impl Turns {
    /// Share it, in turn.
    pub async fn share(&self) -> Shared {
        Arc::clone(&self.lock).read_owned().await
    }

    /// Share it before those that wait to have it alone, for what somebody waits for; one that has it alone
    /// already is waited for.
    pub async fn share_first(&self) -> Shared {
        if let Ok(shared) = tokio::time::timeout(IN_TURN, self.share()).await {
            return shared;
        }
        self.first.send_modify(|count| *count += 1);
        let _first = First(&self.first);
        self.share().await
    }

    /// Have it alone, for an operation, once nobody shares it; whoever goes first goes first.
    pub async fn alone(&self, op: i64) -> Exclusive {
        let mut first = self.first.subscribe();
        loop {
            let _ = first.wait_for(|count| *count == 0).await;
            let someone = async {
                let _ = first.wait_for(|count| *count > 0).await;
            };
            tokio::select! {
                alone = Arc::clone(&self.lock).write_owned() => {
                    self.holder.store(op, Ordering::SeqCst);
                    return alone;
                }
                () = someone => {}
            }
        }
    }

    /// Share it if it can be now, never before one that waits to have it alone.
    pub fn try_share(&self) -> Option<Shared> {
        Arc::clone(&self.lock).try_read_owned().ok()
    }

    /// Have it alone, for an operation, if nobody uses it now.
    pub fn try_alone(&self, op: i64) -> Option<Exclusive> {
        let alone = Arc::clone(&self.lock).try_write_owned().ok()?;
        self.holder.store(op, Ordering::SeqCst);
        Some(alone)
    }

    /// The operation that has it alone, for who waits though it goes first.
    pub fn holder(&self) -> i64 {
        self.holder.load(Ordering::SeqCst)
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
        assert!(!check.is_finished() && !prune.is_finished());
        // They are waiting again: one in its turn is behind them.
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(turns.try_share().is_none());
        drop(long);
        let alone = soon(async {
            tokio::select! { one = check => (one, 7), one = prune => (one, 8) }
        });
        let (one, holder) = alone.await.unwrap();
        assert_eq!(turns.holder(), holder);
        // One that has it already is waited for, and is the next one no more.
        assert!(soon(turns.share_first()).await.is_none());
        drop(one);
        assert!(soon(turns.share_first()).await.is_some());
    }

    /// Reads that follow each other, each begun before the one before it ends, do not keep the turn from who
    /// waits to have it alone.
    #[tokio::test]
    async fn short_reads_do_not_keep_the_turn() {
        let turns = Arc::new(Turns::default());
        let reads = (0..40).map(|at| {
            let turns = Arc::clone(&turns);
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(20 * at)).await;
                let _shared = turns.share_first().await;
                tokio::time::sleep(Duration::from_millis(50)).await;
            })
        });
        let reads: Vec<_> = reads.collect();
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert!(soon(turns.alone(1)).await.is_some());
        assert!(!reads.last().unwrap().is_finished());
        for read in reads {
            read.await.unwrap();
        }
        assert!(turns.try_alone(2).is_some());
        assert_eq!(turns.holder(), 2);
    }
}
