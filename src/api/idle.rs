//! A download that nobody takes any more. One that is paused in the browser keeps its connection for as long as the
//! browser is open, and with it restic, restic's lock in the repository and the share of it that a prune or a check
//! waits for. So one that stands still for IDLE because of who takes it is let go. When it is the storage that is slow
//! it is not: there restic knows when to give up.

use std::io;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::Poll;
use std::time::{Duration, Instant};

use axum::body::Bytes;
use futures_util::Stream;
use tokio_util::sync::CancellationToken;

use crate::procs::lock;

/// How long a download waits for who takes it.
pub(super) const IDLE: Duration = Duration::from_secs(if cfg!(test) { 2 } else { 3600 });

/// A piece of what is downloaded, or why there is no more.
type Piece = io::Result<Bytes>;

/// What is downloaded, and since when it waits.
struct Held<S> {
    /// What gives it, with all that it holds; None once it was let go.
    from: Option<Pin<Box<S>>>,
    /// When it gave a piece last; None while it is asked for the next.
    since: Option<Instant>,
}

// ---------------------------
//   while_taken
// ---------------------------
/// A download that is let go, with all that it holds, when nobody asks for the next piece for limit: left is called
/// then, and who asks later finds it broken off.
pub(super) fn while_taken<S>(
    from: S,
    limit: Duration,
    left: impl FnOnce() + Send + 'static,
) -> impl Stream<Item = Piece> + Send + 'static
where
    S: Stream<Item = Piece> + Send + 'static,
{
    let held = Arc::new(Mutex::new(Held {
        from: Some(Box::pin(from)),
        since: Some(Instant::now()),
    }));
    let over = CancellationToken::new();
    let (seen, ended) = (Arc::downgrade(&held), over.clone());
    tokio::spawn(async move {
        let mut wait = limit;
        loop {
            tokio::select! {
                () = ended.cancelled() => return,
                () = tokio::time::sleep(wait) => {}
            }
            let Some(there) = seen.upgrade() else { return };
            let mut held = lock(&there);
            let still = held.since.map_or(Duration::ZERO, |since| since.elapsed());
            wait = limit.saturating_sub(still);
            if wait.is_zero() {
                held.from = None;
                drop(held);
                return left();
            }
        }
    });
    let over = over.drop_guard();
    futures_util::stream::poll_fn(move |context| {
        // It goes with this: nobody is to look after what is over.
        let _ = &over;
        let mut held = lock(&held);
        let Some(from) = held.from.as_mut() else {
            return Poll::Ready(Some(Err(io::Error::other("nobody took it"))));
        };
        let piece = from.as_mut().poll_next(context);
        held.since = piece.is_ready().then(Instant::now);
        piece
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::StreamExt as _;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Counts when it is dropped, as what a download holds is let go.
    struct Lock(Arc<AtomicUsize>);

    impl Drop for Lock {
        /// One more was let go.
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    /// A download of pieces that take so long each, and holds a lock.
    fn pieces(each: Duration, lock: Lock) -> impl Stream<Item = Piece> + Send + 'static {
        futures_util::stream::unfold((0u8, lock), move |(at, lock)| async move {
            tokio::time::sleep(each).await;
            (at < 3).then(|| (Ok(Bytes::from(vec![at])), (at + 1, lock)))
        })
    }

    /// One that nobody takes is let go; one that is slow by itself is not, nor one taken now and then; and one that
    /// is over, or given up, is let go at once.
    #[tokio::test]
    async fn a_download_that_nobody_takes_is_let_go() {
        let limit = Duration::from_millis(400);
        let (gone, left) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let of = |each: u64| {
            let left = Arc::clone(&left);
            let from = pieces(Duration::from_millis(each), Lock(Arc::clone(&gone)));
            Box::pin(while_taken(from, limit, move || {
                left.fetch_add(1, Ordering::SeqCst);
            }))
        };
        let told = || (gone.load(Ordering::SeqCst), left.load(Ordering::SeqCst));

        let mut slow = of(600);
        for at in 0..3u8 {
            assert_eq!(slow.next().await.unwrap().unwrap(), vec![at]);
            tokio::time::sleep(limit / 4).await;
        }
        assert!(slow.next().await.is_none());
        assert_eq!(told(), (1, 0), "it was taken to its end");
        drop(slow);

        let mut paused = of(0);
        assert!(paused.next().await.unwrap().is_ok());
        tokio::time::sleep(limit / 2).await;
        assert_eq!(told(), (1, 0));
        tokio::time::sleep(limit * 2).await;
        assert_eq!(told(), (2, 1), "what it held is let go");
        assert!(paused.next().await.unwrap().is_err(), "never taken for whole");
        drop(paused);

        let given_up = of(0);
        drop(given_up);
        assert_eq!(told(), (3, 1));
        tokio::time::sleep(limit * 2).await;
        assert_eq!(told(), (3, 1));
    }
}
