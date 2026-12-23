//! Checkout reads on several threads.
//!
//! A checked read opens a file and its directory several times
//! ([`super::source::read_bytes`]). On Windows, where a scanner of the host
//! looks at each open, one file takes milliseconds. One thread took 44 seconds
//! for the 6,522 unchanged files of dotnet/efcore.

use std::num::NonZeroUsize;
use std::sync::{Mutex, PoisonError};

use anyhow::Result;

/// The most files that one sync reads at once. The reads wait for the file
/// system, not for a CPU. Each read holds at most one file, so the memory of a
/// scan stays below this count times
/// [`MAX_FILE_BYTES`](super::walker::MAX_FILE_BYTES).
const READERS: usize = 16;

/// Runs `work` on each of `items`, on up to [`READERS`] threads, and returns
/// the results in the order of `items`.
///
/// # Errors
///
/// The error of the first item, in their order, whose work failed. No thread
/// starts another item after a failure.
pub(super) fn map<T, R, F>(items: Vec<T>, work: F) -> Result<Vec<R>>
where
    T: Send,
    R: Send,
    F: Fn(T) -> Result<R> + Sync,
{
    let threads = std::thread::available_parallelism()
        .map_or(1, NonZeroUsize::get)
        .clamp(2, READERS)
        .min(items.len());
    if threads < 2 {
        return items.into_iter().map(work).collect();
    }
    let queue = Mutex::new(Some(items.into_iter().enumerate()));
    let next = || {
        queue
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_mut()
            .and_then(Iterator::next)
    };
    let run = || {
        let mut done = Vec::new();
        while let Some((index, item)) = next() {
            let result = work(item);
            let failed = result.is_err();
            done.push((index, result));
            if failed {
                *queue.lock().unwrap_or_else(PoisonError::into_inner) = None;
            }
        }
        done
    };
    let mut results = std::thread::scope(|scope| {
        let helpers: Vec<_> = (1..threads).map(|_| scope.spawn(run)).collect();
        let mut results = run();
        for helper in helpers {
            match helper.join() {
                Ok(done) => results.extend(done),
                Err(panic) => std::panic::resume_unwind(panic),
            }
        }
        results
    });
    results.sort_unstable_by_key(|(index, _)| *index);
    results.into_iter().map(|(_, result)| result).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Barrier;

    #[test]
    fn results_keep_the_order_of_the_items() {
        let expected: Vec<_> = (0..1000).map(|item| item * 2).collect();
        assert_eq!(
            map((0..1000).collect(), |item| Ok(item * 2)).unwrap(),
            expected
        );
        assert_eq!(map(Vec::<u8>::new(), Ok).unwrap(), Vec::<u8>::new());
    }

    /// Two items that wait for each other end only on two threads.
    #[test]
    fn items_run_at_the_same_time() {
        let both = Barrier::new(2);
        map(vec![(), ()], |()| {
            both.wait();
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn the_first_failed_item_gives_the_error() {
        let both = Barrier::new(2);
        let error = map(vec!["first", "second"], |item| -> Result<()> {
            both.wait();
            anyhow::bail!("{item} failed")
        })
        .unwrap_err();
        assert_eq!(error.to_string(), "first failed");
    }
}
