// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

use super::{Arc, AtomicBool, Duration, Instant, Ordering, Root, thread};
use crate::cancel_marker::CancelMarker;

pub(super) struct CancelObserverGuard {
    pub(super) marker: Arc<CancelMarker>,
    done: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl Drop for CancelObserverGuard {
    fn drop(&mut self) {
        self.done.store(true, Ordering::Release);
        if let Some(h) = self.handle.take() {
            h.thread().unpark();
            let _ = h.join();
        }
    }
}

// Cancellation is cooperative and seconds-scale: the runner writes the marker
// and then waits 25 seconds before SIGTERM/SIGKILL escalation. Start close to
// the old 15 ms latency, then back off exponentially to a half-second cap.
// This keeps worst-case marker observation well below one second while reducing
// a ten-minute idle watch from about 40,000 rooted reads to about 1,200.
const CANCEL_POLL_INITIAL: Duration = Duration::from_millis(10);
const CANCEL_POLL_MAX: Duration = Duration::from_millis(500);

fn next_cancel_poll_interval(current: Duration) -> Duration {
    std::cmp::min(current * 2, CANCEL_POLL_MAX)
}

pub(super) fn spawn_cancel_observer(
    watcher_root: Root,
    pinned_dev: u64,
    pinned_inode: u64,
    deadline: Option<crate::model_client::Deadline>,
) -> std::io::Result<(Arc<AtomicBool>, CancelObserverGuard)> {
    let cancelled_flag = Arc::new(AtomicBool::new(false));
    let done_flag = Arc::new(AtomicBool::new(false));

    let marker = Arc::new(CancelMarker::new(watcher_root, pinned_dev, pinned_inode));
    let watcher_marker = Arc::clone(&marker);
    let watcher_cancel = Arc::clone(&cancelled_flag);
    let watcher_done = Arc::clone(&done_flag);

    let join_handle = thread::Builder::new().spawn(move || {
        let mut poll_interval = CANCEL_POLL_INITIAL;
        while !watcher_done.load(Ordering::Acquire) {
            thread::park_timeout(poll_interval);
            if watcher_done.load(Ordering::Acquire) {
                break;
            }
            if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                watcher_cancel.store(true, Ordering::Release);
                break;
            }
            if watcher_marker.cancelled() {
                watcher_cancel.store(true, Ordering::Release);
                break;
            }
            poll_interval = next_cancel_poll_interval(poll_interval);
        }
    })?;

    Ok((
        cancelled_flag,
        CancelObserverGuard {
            marker,
            done: done_flag,
            handle: Some(join_handle),
        },
    ))
}

#[cfg(test)]
mod cancel_observer_tests {
    use super::*;

    #[test]
    fn cancel_poll_backoff_reaches_half_second_cap() {
        let mut interval = CANCEL_POLL_INITIAL;
        let mut observed = Vec::new();
        for _ in 0..8 {
            observed.push(interval.as_millis());
            interval = next_cancel_poll_interval(interval);
        }
        assert_eq!(observed, vec![10, 20, 40, 80, 160, 320, 500, 500]);
    }
}
