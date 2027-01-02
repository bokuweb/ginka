//! Running the same read over many places at once.

use std::sync::Mutex;

/// Reads at a time, at most. Each is mostly a git process, which uses several
/// cores itself and reads the same disk.
const AT_ONCE: usize = 4;

/// `work` on each of `items`, a few at a time, answered in their order.
///
/// For reads that wait on a subprocess; it blocks until all are done.
pub(crate) fn each<T: Send, R: Send>(items: Vec<T>, work: impl Fn(T) -> R + Sync) -> Vec<R> {
    let cores = std::thread::available_parallelism().map_or(1, usize::from);
    let threads = AT_ONCE.min(cores).min(items.len());
    if threads <= 1 {
        return items.into_iter().map(work).collect();
    }
    let left = Mutex::new(items.into_iter().enumerate());
    // Returns with the lock released, so nothing waits on the work itself.
    let next = || left.lock().unwrap_or_else(|e| e.into_inner()).next();
    let mut done: Vec<(usize, R)> = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..threads)
            .map(|_| {
                scope.spawn(|| {
                    std::iter::from_fn(next)
                        .map(|(index, item)| (index, work(item)))
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        workers
            .into_iter()
            .flat_map(|worker| {
                worker
                    .join()
                    .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
            })
            .collect()
    });
    done.sort_by_key(|(index, _)| *index);
    done.into_iter().map(|(_, answer)| answer).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_keep_the_order_of_what_was_asked() {
        assert!(each(Vec::<u64>::new(), |item| item).is_empty());
        let doubled = each((0..50u64).collect(), |item| {
            // The first ones finish last.
            std::thread::sleep(std::time::Duration::from_micros(500 - item * 10));
            item * 2
        });
        assert_eq!(doubled, (0..50).map(|item| item * 2).collect::<Vec<_>>());
    }
}
