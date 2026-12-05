//! Asynchronous highlight worker (spec §2.3 / §9.3 / E-5).
//!
//! # Invariant: the UI thread never waits for a parse (P5)
//!
//! When the UI thread receives an edit, it does only two things:
//!
//! 1. Immediately apply **only the position fix-up** equivalent to `Tree::edit` (O(log n))
//! 2. **Fire and forget** the latest text to the worker (without blocking)
//!
//! The actual parse runs on the worker thread, and when it finishes the
//! `HighlightMap` is swapped as a whole `Arc`. Unparsed lines are drawn as plain text
//! (spec §9.3), so rendering never stops waiting for a parse.
//!
//! # Request coalescing
//!
//! During continuous typing, many edits arrive while the worker is doing one parse.
//! Queueing them would make it keep parsing old text forever, so
//! **there is only one request slot**, and a new request overwrites it. The worker
//! always sees only the latest text.
//!
//! The design does not `send` on a bounded channel and block, because the UI thread would
//! then be dragged along by the worker's progress and freeze (the same failure as N-10 in
//! RustLogView itself).

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;

use edicore_render::sources::HighlightMapSource;

use crate::parser::SyntaxParser;
use crate::token::TokenTheme;

/// A parse request to the worker.
struct Request {
    text: Arc<str>,
    /// Version of the corresponding `Document`
    version: u64,
}

/// Request slot. Always holds only the latest one.
#[derive(Default)]
struct Slot {
    pending: Mutex<Option<Request>>,
    ready: Condvar,
}

/// Asynchronous highlight worker (spec §9.3).
pub struct HighlightWorker {
    slot: Arc<Slot>,
    stop: Arc<AtomicBool>,
    /// Latest applied version (for tests / synchronization)
    applied: Arc<AtomicU64>,
    handle: Option<JoinHandle<()>>,
}

impl HighlightWorker {
    /// Starts the worker thread.
    ///
    /// `sink` is the render side's `HighlightMapSource`. Each finished parse only swaps
    /// the `Arc` (spec §2.3).
    #[expect(clippy::excessive_nesting, reason = "legacy")]
    pub fn spawn(
        mut parser: Box<dyn SyntaxParser>,
        sink: Arc<HighlightMapSource>,
        theme: TokenTheme,
    ) -> HighlightWorker {
        let slot = Arc::new(Slot::default());
        let stop = Arc::new(AtomicBool::new(false));
        let applied = Arc::new(AtomicU64::new(0));

        let worker_slot = Arc::clone(&slot);
        let worker_stop = Arc::clone(&stop);
        let worker_applied = Arc::clone(&applied);
        let handle = std::thread::Builder::new()
            .name("edicore-syntax".to_owned())
            .spawn(move || loop {
                let request = {
                    let Ok(mut pending) = worker_slot.pending.lock() else {
                        return;
                    };
                    loop {
                        if worker_stop.load(Ordering::Acquire) {
                            return;
                        }
                        if let Some(r) = pending.take() {
                            break r;
                        }
                        let Ok(next) = worker_slot.ready.wait(pending) else {
                            return;
                        };
                        pending = next;
                    }
                };

                let tokens = parser.parse(&request.text);
                // If an even newer request arrived during the parse, discard this result and
                // redo the latest text (do not overwrite with an old result)
                let superseded = worker_slot
                    .pending
                    .lock()
                    .map(|p| p.as_ref().is_some_and(|r| r.version > request.version))
                    .unwrap_or(false);
                if superseded {
                    continue;
                }
                sink.replace(Arc::new(theme.to_highlight_map(&tokens)));
                worker_applied.store(request.version, Ordering::Release);
            })
            .ok();

        HighlightWorker {
            slot,
            stop,
            applied,
            handle,
        }
    }

    /// Requests a parse. **Returns immediately** (spec §2.3 / P5).
    ///
    /// If the worker is busy, the request slot is overwritten and only the latest text
    /// gets parsed.
    pub fn request(&self, text: Arc<str>, version: u64) {
        let Ok(mut pending) = self.slot.pending.lock() else {
            return;
        };
        // Do not overwrite with a request for an older version (ordering guarantee)
        if pending.as_ref().is_some_and(|r| r.version > version) {
            return;
        }
        *pending = Some(Request { text, version });
        self.slot.ready.notify_one();
    }

    /// Latest applied version.
    #[must_use]
    pub fn applied_version(&self) -> u64 {
        self.applied.load(Ordering::Acquire)
    }

    /// Waits until the given version or newer has been applied (for tests).
    ///
    /// The production render path **never calls** this. The moment it is designed to wait,
    /// P5 (zero waiting on parses) breaks.
    pub fn wait_for(&self, version: u64, timeout: std::time::Duration) -> bool {
        let deadline = std::time::Instant::now() + timeout;
        while self.applied_version() < version {
            if std::time::Instant::now() >= deadline {
                return false;
            }
            std::thread::yield_now();
        }
        true
    }
}

impl Drop for HighlightWorker {
    fn drop(&mut self) {
        {
            // ⚠ Set it while holding the lock. The worker holds the lock from "checking stop"
            // until "entering wait", so setting it and notifying without the lock can drop the
            // notification into that gap, leaving the worker asleep and join never returning.
            let _pending = self.slot.pending.lock();
            self.stop.store(true, Ordering::Release);
        }
        self.slot.ready.notify_all();
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::LogTokenizer;
    use crate::token::{Token, TokenKind};
    use std::time::Duration;

    /// A slow parser. Used to verify that the UI thread is not made to wait.
    struct SlowParser {
        delay: Duration,
    }

    impl SyntaxParser for SlowParser {
        fn parse(&mut self, _text: &str) -> Vec<Token> {
            std::thread::sleep(self.delay);
            vec![Token {
                line: 0,
                bytes: 0..1,
                kind: TokenKind::Keyword,
            }]
        }
    }

    /// E-5 completion condition: the UI does not block on a parse even right after an edit.
    #[test]
    fn request_returns_immediately_even_with_a_slow_parser() {
        let sink = Arc::new(HighlightMapSource::new());
        let worker = HighlightWorker::spawn(
            Box::new(SlowParser {
                delay: Duration::from_millis(80),
            }),
            Arc::clone(&sink),
            TokenTheme::default(),
        );

        // Simulate continuous input from the "UI thread". If even one call blocked for the
        // parse time, this total would far exceed 80ms.
        let start = std::time::Instant::now();
        for v in 1..=50u64 {
            worker.request(Arc::from("fn main() {}"), v);
        }
        let elapsed = start.elapsed();
        assert!(
            elapsed < Duration::from_millis(20),
            "request is blocking: {elapsed:?}"
        );
    }

    /// Consecutive requests are coalesced, and the latest version is eventually applied.
    #[test]
    fn requests_coalesce_to_the_latest_version() {
        let sink = Arc::new(HighlightMapSource::new());
        let worker = HighlightWorker::spawn(
            Box::new(SlowParser {
                delay: Duration::from_millis(5),
            }),
            Arc::clone(&sink),
            TokenTheme::default(),
        );
        for v in 1..=20u64 {
            worker.request(Arc::from("x"), v);
        }
        assert!(
            worker.wait_for(20, Duration::from_secs(5)),
            "the latest version is not applied"
        );
        assert_eq!(worker.applied_version(), 20);
    }

    /// Can stop even when dropped right after creation. If the `Drop` notification fell into
    /// the gap just before the worker started waiting, `join` would never return.
    #[test]
    fn dropping_right_after_spawn_never_hangs() {
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for _ in 0..2000 {
                drop(HighlightWorker::spawn(
                    Box::new(LogTokenizer::new()),
                    Arc::new(HighlightMapSource::new()),
                    TokenTheme::default(),
                ));
            }
            let _ = done_tx.send(());
        });
        assert!(
            done_rx.recv_timeout(Duration::from_secs(60)).is_ok(),
            "HighlightWorker Drop does not return"
        );
    }

    /// The actual tokenization result reaches the sink.
    #[test]
    fn results_reach_the_sink() {
        let sink = Arc::new(HighlightMapSource::new());
        let before = {
            use edicore_render::DecorationSource;
            sink.version()
        };
        let worker = HighlightWorker::spawn(
            Box::new(LogTokenizer::new()),
            Arc::clone(&sink),
            TokenTheme::default(),
        );
        worker.request(Arc::from("2026-04-01 12:00:00 ERROR boom\n"), 1);
        assert!(worker.wait_for(1, Duration::from_secs(5)));
        use edicore_render::DecorationSource;
        assert!(sink.version() > before, "sink was not updated");
    }

    /// A request for an older version does not overtake a newer request.
    #[test]
    fn stale_requests_do_not_overwrite_newer_ones() {
        let sink = Arc::new(HighlightMapSource::new());
        let worker = HighlightWorker::spawn(
            Box::new(SlowParser {
                delay: Duration::from_millis(30),
            }),
            Arc::clone(&sink),
            TokenTheme::default(),
        );
        worker.request(Arc::from("new"), 10);
        worker.request(Arc::from("old"), 3); // does not overtake
        assert!(worker.wait_for(10, Duration::from_secs(5)));
        assert_eq!(worker.applied_version(), 10);
    }
}
