//! Cooperative cancellation scope and cancellable subprocess runner for `zil-prove`.
//!
//! Ensures external solver processes (`z3`, `cvc5`, `lean`) are terminated immediately
//! via `child.kill()` when a [`CancellationToken`] is triggered or a timeout expires,
//! while draining stdout/stderr on scoped threads so large solver outputs never deadlock.

#![forbid(unsafe_code)]

use std::cell::RefCell;
use std::io::{ErrorKind, Read, Write};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};
use zil_base::CancellationToken;

thread_local! {
    static ACTIVE_CANCEL: RefCell<Option<CancellationToken>> = const { RefCell::new(None) };
}

/// RAII thread-local guard binding `token` for the duration of a `zil-prove` invocation.
pub(crate) struct ActiveCancelScope {
    prev: Option<CancellationToken>,
}

impl ActiveCancelScope {
    pub(crate) fn enter(token: Option<&CancellationToken>) -> Self {
        let prev = ACTIVE_CANCEL.with(|cell| cell.borrow_mut().replace_opt(token.cloned()));
        Self { prev }
    }
}

trait ReplaceOpt<T> {
    fn replace_opt(&mut self, next: Option<T>) -> Option<T>;
}

impl<T> ReplaceOpt<T> for Option<T> {
    fn replace_opt(&mut self, next: Option<T>) -> Option<T> {
        std::mem::replace(self, next)
    }
}

impl Drop for ActiveCancelScope {
    fn drop(&mut self) {
        let prev = self.prev.take();
        ACTIVE_CANCEL.with(|cell| {
            *cell.borrow_mut() = prev;
        });
    }
}

/// Returns `true` if the active `zil-prove` cancellation token has been cancelled.
#[inline]
pub fn is_prove_cancelled() -> bool {
    ACTIVE_CANCEL.with(|cell| {
        cell.borrow()
            .as_ref()
            .is_some_and(CancellationToken::is_cancelled)
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SubprocessError {
    Cancelled,
    NotFound(String),
    Timeout(String),
    Io(String),
}

/// Runs `cmd` with optional `stdin_bytes` and `timeout`, checking [`is_prove_cancelled`]
/// every 10 ms and terminating the child process immediately on cancel or timeout.
pub(crate) fn run_child_cancellable(
    mut cmd: Command,
    tool_label: &str,
    stdin_bytes: Option<&[u8]>,
    timeout: Duration,
) -> Result<Output, SubprocessError> {
    if is_prove_cancelled() {
        return Err(SubprocessError::Cancelled);
    }
    cmd.stdin(if stdin_bytes.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    })
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());

    let mut child = cmd.spawn().map_err(|e| {
        if e.kind() == ErrorKind::NotFound {
            SubprocessError::NotFound(format!("`{tool_label}` executable not found"))
        } else {
            SubprocessError::Io(format!("failed to launch `{tool_label}`: {e}"))
        }
    })?;

    if let (Some(bytes), Some(mut stdin)) = (stdin_bytes, child.stdin.take()) {
        if let Err(e) = stdin.write_all(bytes) {
            let _ = child.kill();
            let _ = child.wait();
            if is_prove_cancelled() {
                return Err(SubprocessError::Cancelled);
            }
            return Err(SubprocessError::Io(format!(
                "failed writing input to `{tool_label}`: {e}"
            )));
        }
        drop(stdin);
    }

    let mut stdout_pipe = child.stdout.take();
    let mut stderr_pipe = child.stderr.take();

    let start = Instant::now();
    std::thread::scope(|scope| {
        let out_handle = scope.spawn(move || {
            let mut buf = Vec::new();
            if let Some(ref mut pipe) = stdout_pipe {
                let _ = pipe.read_to_end(&mut buf);
            }
            buf
        });
        let err_handle = scope.spawn(move || {
            let mut buf = Vec::new();
            if let Some(ref mut pipe) = stderr_pipe {
                let _ = pipe.read_to_end(&mut buf);
            }
            buf
        });

        let status = loop {
            if is_prove_cancelled() {
                let _ = child.kill();
                let _ = child.wait();
                return Err(SubprocessError::Cancelled);
            }
            match child.try_wait() {
                Ok(Some(st)) => break st,
                Ok(None) => {
                    if start.elapsed() > timeout {
                        let _ = child.kill();
                        let _ = child.wait();
                        return Err(SubprocessError::Timeout(format!(
                            "`{tool_label}` timed out after {} ms",
                            timeout.as_millis()
                        )));
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(e) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(SubprocessError::Io(format!(
                        "failed waiting on `{tool_label}`: {e}"
                    )));
                }
            }
        };

        let stdout = out_handle.join().unwrap_or_default();
        let stderr = err_handle.join().unwrap_or_default();
        Ok(Output {
            status,
            stdout,
            stderr,
        })
    })
}
