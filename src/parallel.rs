//! Runs one function over many items on all CPU cores. Loading Sponza decodes 69
//! images and builds their mipmaps, which takes over a second on one core.

use std::sync::atomic::{AtomicUsize, Ordering};

/// The same as `items.iter().map(f).collect()`, but spread over one thread per CPU
/// core. Each thread takes the next item that no thread has taken yet, so a few slow
/// items don't leave the other threads idle. The results are in `items` order.
pub fn map<T: Sync, R: Send>(items: &[T], f: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let next = AtomicUsize::new(0);
    let threads = std::thread::available_parallelism()
        .map_or(1, |n| n.get())
        .min(items.len());
    let mut results: Vec<Option<R>> = (0..items.len()).map(|_| None).collect();
    std::thread::scope(|scope| {
        let workers: Vec<_> = (0..threads)
            .map(|_| {
                scope.spawn(|| {
                    let mut done = Vec::new();
                    loop {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        let Some(item) = items.get(i) else { break };
                        done.push((i, f(item)));
                    }
                    done
                })
            })
            .collect();
        for worker in workers {
            // `join` fails only if `f` panicked: pass the panic on.
            let done = worker
                .join()
                .unwrap_or_else(|panic| std::panic::resume_unwind(panic));
            for (i, result) in done {
                results[i] = Some(result);
            }
        }
    });
    // Every index below `items.len()` was taken by exactly one thread.
    results.into_iter().map(Option::unwrap).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn results_keep_the_order_of_the_items() {
        let items: Vec<u32> = (0..1000).collect();
        assert_eq!(
            map(&items, |&i| i * 2),
            items.iter().map(|i| i * 2).collect::<Vec<_>>()
        );
    }

    #[test]
    fn no_items_give_no_results() {
        assert!(map(&[] as &[u32], |&i| i).is_empty());
    }
}
