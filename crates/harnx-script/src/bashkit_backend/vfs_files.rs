//! Lists the regular files a finished run left in its root in-memory
//! filesystem, so callers can warn that they are discarded with the run.
//!
//! This is the only place that walks BashKit's filesystem after a run; keep
//! BashKit API changes (for example the 0.22 bump) here. Avoid
//! `InMemoryFs::snapshot` / `vfs_snapshot`: in BashKit 0.21.1 it takes a write
//! lock, materializes lazy files, and clones all file contents.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::{CancellationToken, FileSystem, InMemoryFs};

/// Caps the walk: each `read_dir` scans the whole entry map, so BashKit's
/// separate file and directory limits don't bound the cost.
const MAX_DIRS_VISITED: usize = 1_000;

/// Wall-clock cap on the walk. It runs after the run's result is final, so a
/// slow walk only delays the report; this keeps that delay small.
const MAX_WALK_TIME: Duration = Duration::from_millis(250);

/// How far one walk may go before it gives up.
#[derive(Clone, Copy)]
struct Budget {
    dirs: usize,
    time: Duration,
}

/// Returns every regular file under `/`, sorted, skipping `/dev` (BashKit's
/// device seeds). Paths are POSIX on every host. Uses directory metadata
/// only; file contents are never copied. A walk that stops early (directory
/// or time budget, error or cancellation) returns an empty list rather than
/// a partial one, as does one cancelled just before it returns.
pub(super) async fn regular_files(fs: &InMemoryFs, cancel: &CancellationToken) -> Vec<String> {
    let budget = Budget {
        dirs: MAX_DIRS_VISITED,
        time: MAX_WALK_TIME,
    };
    walk(fs, cancel, budget).await.unwrap_or_default()
}

async fn walk(fs: &InMemoryFs, cancel: &CancellationToken, budget: Budget) -> Option<Vec<String>> {
    walk_with(fs, cancel, budget, Instant::now, || {}).await
}

/// `walk` with its clock and a hook run after each `read_dir` supplied by
/// the caller, so tests can move time or cancel while a read is in flight.
// qual:allow(iosp) — The bounded worklist checks its budget and cancellation between directory reads.
async fn walk_with(
    fs: &InMemoryFs,
    cancel: &CancellationToken,
    budget: Budget,
    now: impl Fn() -> Instant,
    mut after_read: impl FnMut(),
) -> Option<Vec<String>> {
    let started = now();
    let mut pending = vec![PathBuf::from("/")];
    let mut files = Vec::new();
    let mut dirs_left = budget.dirs;
    // Checked after every yield, including the last: cancellation or the
    // deadline can arrive while this task is parked. The time budget bounds
    // when the next directory read may start; it doesn't discard a walk whose
    // last read finished late.
    let stopped = || cancel.is_cancelled() || now().duration_since(started) > budget.time;
    while let Some(dir) = pending.pop() {
        if dirs_left == 0 {
            return None;
        }
        dirs_left -= 1;
        // `InMemoryFs::read_dir` never awaits: it scans the entry map under
        // a std lock. Yield between directories so a large walk doesn't hold
        // the runtime thread for its whole length.
        tokio::task::yield_now().await;
        if stopped() {
            return None;
        }
        let entries = fs.read_dir(&dir).await.ok()?;
        after_read();
        add_entries(&dir, entries, &mut pending, &mut files);
    }
    if cancel.is_cancelled() {
        return None;
    }
    files.sort();
    Some(files)
}

/// Queues subdirectories other than `/dev` and records regular files.
fn add_entries(
    dir: &Path,
    entries: Vec<bashkit::DirEntry>,
    pending: &mut Vec<PathBuf>,
    files: &mut Vec<String>,
) {
    for entry in entries {
        // `Path::join` would insert `\` on Windows; VFS paths are POSIX.
        let path = bashkit::vfs_join(dir, &entry.name);
        let file_type = entry.metadata.file_type;
        if file_type.is_dir() && path != Path::new("/dev") {
            pending.push(path);
        } else if file_type.is_file() {
            files.push(path.to_string_lossy().into_owned());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fs_with(files: &[&str]) -> InMemoryFs {
        let fs = InMemoryFs::new();
        for file in files {
            fs.add_file(file, b"x", 0o644);
        }
        fs
    }

    #[tokio::test]
    async fn seeds_alone_list_nothing() {
        let fs = InMemoryFs::new();
        assert!(regular_files(&fs, &CancellationToken::new())
            .await
            .is_empty());
    }

    /// No directory cap and an hour of time: long enough that a stalled
    /// test thread can't make a walk that should finish give up.
    const ROOMY: Budget = Budget {
        dirs: MAX_DIRS_VISITED,
        time: Duration::from_secs(3600),
    };

    #[tokio::test]
    async fn lists_nested_files_sorted_and_skips_dev() {
        let fs = fs_with(&["/tmp/z", "/tmp/d/b", "/a", "/dev/extra"]);
        fs.add_dir("/tmp/empty", 0o755);
        assert_eq!(
            walk(&fs, &CancellationToken::new(), ROOMY).await.unwrap(),
            ["/a", "/tmp/d/b", "/tmp/z"]
        );
    }

    #[tokio::test]
    async fn budget_or_cancellation_yields_nothing() {
        let fs = fs_with(&["/tmp/a", "/tmp/d/b"]);
        let cancel = CancellationToken::new();
        let dirs = |dirs| Budget { dirs, ..ROOMY };
        // `/`, `/tmp`, `/tmp/d`, `/home`, `/home/user`: five directories.
        assert!(walk(&fs, &cancel, dirs(4)).await.is_none());
        assert_eq!(walk(&fs, &cancel, dirs(5)).await.unwrap().len(), 2);
        let no_time = Budget {
            dirs: MAX_DIRS_VISITED,
            time: Duration::ZERO,
        };
        std::thread::sleep(Duration::from_millis(1));
        assert!(walk(&fs, &cancel, no_time).await.is_none());
        cancel.cancel();
        assert!(regular_files(&fs, &cancel).await.is_empty());
    }

    /// A walk over the largest tree it accepts stays within its time cap and
    /// lets other tasks on a single-threaded runtime run between directories.
    #[tokio::test(flavor = "current_thread")]
    async fn large_walk_is_bounded_and_yields() {
        let fs = InMemoryFs::new();
        for n in 0..MAX_DIRS_VISITED * 2 {
            fs.add_file(format!("/tmp/d{n}/f"), b"x", 0o644);
        }
        let ticks = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let ticker = tokio::spawn({
            let ticks = ticks.clone();
            async move {
                loop {
                    ticks.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    tokio::task::yield_now().await;
                }
            }
        });
        let started = Instant::now();
        // More directories than the cap: the walk gives up with nothing.
        assert!(regular_files(&fs, &CancellationToken::new())
            .await
            .is_empty());
        let elapsed = started.elapsed();
        ticker.abort();
        // The cap stops the walk within one directory read of 250 ms; the
        // wide margin only absorbs scheduling delay on a loaded CI host.
        assert!(elapsed < MAX_WALK_TIME * 20, "{elapsed:?}");
        assert!(ticks.load(std::sync::atomic::Ordering::Relaxed) > 0);
    }

    /// Polls `walk` by hand on a single thread against a test clock that only
    /// moves when told to. `InMemoryFs::read_dir` never suspends, so each
    /// `Pending` is the walk parked at one `yield_now`.
    mod parked {
        use std::cell::Cell;
        use std::future::Future;
        use std::task::{Context, Poll, Waker};

        use super::*;

        /// Budget for walks on the test clock; interruptions move the clock
        /// past it.
        const BUDGET: Budget = Budget {
            dirs: MAX_DIRS_VISITED,
            time: Duration::from_secs(1),
        };

        fn poll<F: Future>(future: std::pin::Pin<&mut F>) -> Poll<F::Output> {
            future.poll(&mut Context::from_waker(Waker::noop()))
        }

        /// Times the walk parks before finishing, one per directory read.
        fn yields(fs: &InMemoryFs) -> usize {
            let cancel = CancellationToken::new();
            let mut walk = std::pin::pin!(walk(fs, &cancel, ROOMY));
            let mut parked = 0;
            while poll(walk.as_mut()).is_pending() {
                parked += 1;
            }
            parked
        }

        /// Runs a walk over `/tmp/a` and `/tmp/d/b`, letting `interrupt` act
        /// on its cancellation token and clock at one point. `at_last_yield`
        /// picks that point: while parked before the last directory read, or
        /// during that read (after `read_dir` returns, before the walk sees
        /// its entries).
        fn interrupted(
            at_last_yield: bool,
            interrupt: impl FnOnce(&CancellationToken, &Cell<Instant>),
        ) -> Option<Vec<String>> {
            let fs = fs_with(&["/tmp/a", "/tmp/d/b"]);
            let last = yields(&fs);
            assert!(last > 1, "{last}");
            let cancel = CancellationToken::new();
            let clock = Cell::new(Instant::now());
            let interrupt = Cell::new(Some(interrupt));
            let fire = || interrupt.take().unwrap()(&cancel, &clock);
            let mut reads = 0;
            let mut walk = std::pin::pin!(walk_with(
                &fs,
                &cancel,
                BUDGET,
                || clock.get(),
                || {
                    reads += 1;
                    if reads == last && !at_last_yield {
                        fire();
                    }
                },
            ));
            for _ in 0..last {
                assert!(poll(walk.as_mut()).is_pending());
            }
            if at_last_yield {
                fire();
            }
            let listed = match poll(walk.as_mut()) {
                Poll::Ready(listed) => listed,
                Poll::Pending => panic!("walk parked again after its last directory"),
            };
            assert!(interrupt.take().is_none(), "interruption never ran");
            listed
        }

        fn cancel(cancel: &CancellationToken, _: &Cell<Instant>) {
            cancel.cancel();
        }

        fn expire(_: &CancellationToken, clock: &Cell<Instant>) {
            clock.set(clock.get() + BUDGET.time * 2);
        }

        #[test]
        fn undisturbed_walk_completes_after_its_last_yield() {
            let listed = interrupted(true, |_, _| {});
            assert_eq!(listed.unwrap(), ["/tmp/a", "/tmp/d/b"]);
        }

        #[test]
        fn cancellation_while_parked_lists_nothing() {
            let listed = interrupted(true, cancel);
            assert!(listed.is_none(), "{listed:?}");
        }

        #[test]
        fn budget_expiring_while_parked_lists_nothing() {
            // The last directory read would start after the budget ran out.
            let listed = interrupted(true, expire);
            assert!(listed.is_none(), "{listed:?}");
        }

        #[test]
        fn cancellation_during_last_read_lists_nothing() {
            let listed = interrupted(false, cancel);
            assert!(listed.is_none(), "{listed:?}");
        }

        #[test]
        fn budget_expiring_during_last_read_keeps_the_listing() {
            // The budget bounds when reads start; this one started in time.
            let listed = interrupted(false, expire);
            assert_eq!(listed.unwrap(), ["/tmp/a", "/tmp/d/b"]);
        }
    }
}
