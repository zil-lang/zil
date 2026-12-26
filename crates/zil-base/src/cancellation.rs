use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

use crate::{Diagnostic, Phase, ResultCategory};

/// Cooperative cancellation token shared across compiler phases and query sessions.
#[derive(Clone, Debug, Default)]
pub struct CancellationToken {
    state: Arc<CancellationState>,
}

#[derive(Debug, Default)]
struct CancellationState {
    requested: AtomicBool,
    deadline: Option<Instant>,
}

impl CancellationToken {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_timeout(timeout: Duration) -> Self {
        Self {
            state: Arc::new(CancellationState {
                requested: AtomicBool::new(false),
                deadline: Instant::now().checked_add(timeout),
            }),
        }
    }

    pub fn cancel(&self) {
        self.state.requested.store(true, Ordering::Release);
    }

    #[inline]
    pub fn is_cancelled(&self) -> bool {
        self.state.requested.load(Ordering::Acquire)
            || self
                .state
                .deadline
                .is_some_and(|deadline| Instant::now() >= deadline)
    }

    #[allow(clippy::result_large_err)]
    pub fn check(&self, phase: Phase) -> Result<(), Diagnostic> {
        if self.is_cancelled() {
            Err(Diagnostic::new(
                phase,
                ResultCategory::Cancelled,
                "E-CANCELLED",
                "compilation was cancelled before publishing this phase",
                None,
            ))
        } else {
            Ok(())
        }
    }
}
