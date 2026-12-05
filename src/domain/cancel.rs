//! Cooperative cancellation of a long-running scan (search, query).
//!
//! A plain shared flag with no I/O, so every layer may hold one.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// Given to the background search thread to check for cancellation.
#[derive(Clone)]
pub struct CancelToken(Arc<AtomicBool>);

/// Held by the UI / controller to cancel a running search.
#[derive(Clone)]
pub struct CancelHandle(Arc<AtomicBool>);

impl CancelToken {
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

impl CancelHandle {
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

/// Create a linked (token, handle) pair.
pub fn cancel_pair() -> (CancelToken, CancelHandle) {
    let flag = Arc::new(AtomicBool::new(false));
    (CancelToken(Arc::clone(&flag)), CancelHandle(flag))
}
