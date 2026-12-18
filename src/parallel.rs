// SPDX-License-Identifier: GPL-3.0-or-later
//! Generic, bounded parallel processing for independent work items.
//! No platform dependencies. Each worker owns its own processing context.
//! Input and output ordering is stable. This is a batch primitive, not yet
//! a streaming scheduler or a decompression implementation.

use std::{num::NonZeroUsize, sync::atomic::{AtomicUsize, Ordering}, thread};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BatchLimits {
    pub workers: NonZeroUsize,
    pub max_items: NonZeroUsize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BatchError {
    TooManyItems,
    WorkerSpawn,
    WorkerPanicked,
    MissingOutput,
}
impl std::fmt::Display for BatchError{
    fn fmt(&self,f:&mut std::fmt::Formatter<'_>)->std::fmt::Result{
        f.write_str(match self{
            Self::TooManyItems=>"batch item limit exceeded",
            Self::WorkerSpawn=>"worker creation failed",
            Self::WorkerPanicked=>"worker panicked",
            Self::MissingOutput=>"worker output missing",
        })
    }
}
impl std::error::Error for BatchError{}

/// The caller owns the byte budget for input and output buffers.
/// The worker factory is called once per worker, allowing context reuse.
pub fn process_ordered<T, R, C, Init, Work>(
    items: &[T],
    limits: BatchLimits,
    init: Init,
    work: Work,
) -> Result<Vec<R>, BatchError>
where
    T: Sync,
    R: Send,
    Init: Fn() -> C + Sync,
    Work: Fn(&mut C, &T) -> R + Sync,
{
    if items.len() > limits.max_items.get() {
        return Err(BatchError::TooManyItems);
    }
    if items.is_empty() {
        return Ok(Vec::new());
    }
    let count = limits.workers.get().min(items.len()).min(64);
    let next = AtomicUsize::new(0);
    thread::scope(|scope| {
        let mut handles = Vec::with_capacity(count);
        let mut spawn_failed = false;
        for _ in 0..count {
            let next = &next;
            let init = &init;
            let work = &work;
            let handle = thread::Builder::new().spawn_scoped(scope, move || {
                let mut context = init();
                let mut completed = Vec::new();
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(item) = items.get(i) else { break };
                    completed.push((i, work(&mut context, item)));
                }
                completed
            });
            match handle {
                Ok(handle) => handles.push(handle),
                Err(_) => {
                    spawn_failed = true;
                    break;
                }
            }
        }
        let mut ordered: Vec<Option<R>> =
            std::iter::repeat_with(|| None).take(items.len()).collect();
        let mut panicked = false;
        for handle in handles {
            match handle.join() {
                Ok(results) => {
                    for (i, result) in results {
                        ordered[i] = Some(result);
                    }
                }
                Err(_) => panicked = true,
            }
        }
        if panicked {
            return Err(BatchError::WorkerPanicked);
        }
        if spawn_failed {
            return Err(BatchError::WorkerSpawn);
        }
        ordered.into_iter().map(|r| r.ok_or(BatchError::MissingOutput)).collect()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn limits(workers: usize, max_items: usize) -> BatchLimits {
        BatchLimits {
            workers: NonZeroUsize::new(workers).unwrap(),
            max_items: NonZeroUsize::new(max_items).unwrap(),
        }
    }

    #[test]
    fn stable_order_with_parallel_workers() {
        let data: Vec<u64> = (0..256).collect();
        for workers in [1, 2, 4, 8] {
            let out = process_ordered(&data, limits(workers, 256), || (), |_, x| x * 2).unwrap();
            assert_eq!(out, data.iter().map(|x| x * 2).collect::<Vec<_>>());
        }
    }

    #[test]
    fn empty_batch() {
        let out = process_ordered(&[] as &[u8], limits(4, 10), || (), |_, x| *x).unwrap();
        assert!(out.is_empty());
    }

    #[test]
    fn rejects_oversized_batch_before_work() {
        let out = process_ordered(&[1, 2], limits(4, 1), || (), |_, _| -> u8 { panic!("no work") });
        assert_eq!(out, Err(BatchError::TooManyItems));
    }

    #[test]
    fn context_reused_with_single_worker() {
        let out = process_ordered(&[0, 0, 0], limits(1, 3), || 0, |c, _| {
            *c += 1;
            *c
        }).unwrap();
        assert_eq!(out, vec![1, 2, 3]);
    }

    #[test]
    fn worker_panic_is_reported() {
        let out = process_ordered(&[1, 2, 3], limits(2, 3), || (), |_, x| {
            assert_ne!(*x, 2);
            *x
        });
        assert_eq!(out, Err(BatchError::WorkerPanicked));
    }

    #[test]
    fn per_item_errors_preserved_in_order() {
        let out = process_ordered(&[1, 0, 2], limits(2, 3), || (), |_, x| 10_i32.checked_div(*x)).unwrap();
        assert_eq!(out, vec![Some(10), None, Some(5)]);
    }
}
