//! Thread-local call-site invocation telemetry for Layer-2 formal prover and
//! external verification tools (`z3`, `cvc5`, `lean`).
//!
//! Counters are incremented ONLY at genuine execution call sites and read back
//! through [`InvocationScope`], ensuring ordinary `check`/`build` reports and
//! explicit `prove` reports share the exact same observation mechanism rather
//! than hardcoding zeros.

use std::cell::Cell;

thread_local! {
    static PROVER_CALLS: Cell<usize> = const { Cell::new(0) };
    static EXTERNAL_SOLVER_INVOCATIONS: Cell<usize> = const { Cell::new(0) };
}

/// Records one genuine invocation of the Layer-2 formal prover entrypoint.
#[inline]
pub fn record_prover_call() {
    PROVER_CALLS.with(|c| c.set(c.get().saturating_add(1)));
}

/// Records one genuine subprocess launch of an external verification tool
/// (`z3`, `cvc5`, or `lean`).
#[inline]
pub fn record_external_solver_invocation() {
    EXTERNAL_SOLVER_INVOCATIONS.with(|c| c.set(c.get().saturating_add(1)));
}

/// Observed invocation counts accumulated within an [`InvocationScope`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct InvocationCounts {
    pub prover_calls: usize,
    pub external_solver_invocations: usize,
}

/// Scoped snapshot capturing real Layer-2 prover and external tool invocations
/// executed on the current thread between [`InvocationScope::begin`] and
/// [`InvocationScope::elapsed`].
#[derive(Clone, Copy, Debug)]
pub struct InvocationScope {
    start_prover_calls: usize,
    start_external_solvers: usize,
}

impl InvocationScope {
    #[inline]
    pub fn begin() -> Self {
        Self {
            start_prover_calls: PROVER_CALLS.with(Cell::get),
            start_external_solvers: EXTERNAL_SOLVER_INVOCATIONS.with(Cell::get),
        }
    }

    #[inline]
    pub fn elapsed(&self) -> InvocationCounts {
        let cur_prover = PROVER_CALLS.with(Cell::get);
        let cur_solver = EXTERNAL_SOLVER_INVOCATIONS.with(Cell::get);
        InvocationCounts {
            prover_calls: cur_prover.saturating_sub(self.start_prover_calls),
            external_solver_invocations: cur_solver.saturating_sub(self.start_external_solvers),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invocation_scope_observes_zero_and_nonzero_deltas() {
        let idle = InvocationScope::begin();
        assert_eq!(
            idle.elapsed(),
            InvocationCounts {
                prover_calls: 0,
                external_solver_invocations: 0,
            }
        );

        let active = InvocationScope::begin();
        record_prover_call();
        record_external_solver_invocation();
        record_external_solver_invocation();
        assert_eq!(
            active.elapsed(),
            InvocationCounts {
                prover_calls: 1,
                external_solver_invocations: 2,
            }
        );
    }
}
