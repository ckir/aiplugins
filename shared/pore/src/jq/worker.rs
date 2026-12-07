// Copyright 2026 Costas Kirgoussios
// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
//
// Source-available software. It is NOT open source.
// Licensed under the PolyForm Noncommercial License 1.0.0 (LICENSE) together
// with the additional terms in LICENSE-ADDENDUM (evaluation grant,
// anti-circumvention). See both files at the repository root.

//! The jq worker: the child side of the wire in `protocol.rs` (spec 6.7).
//!
//! A front's `main` is an ordinary function that checks its first argument and,
//! when it is `--jq-worker`, calls [`worker_main`] with the number that follows
//! it before anything else runs. In particular no async runtime may exist yet:
//! a `#[tokio::main]` attribute would build the runtime and its thread stacks
//! before the memory limit is set.
//!
//! The worker installs no `log` logger, so `debug` and `stderr` in a filter
//! write nothing.

use std::io::{Read, Write};
use std::ops::ControlFlow;

use super::engine::{JqEngine, JqError};
use super::protocol::{self, ErrorKind};

/// Run the worker with `memory_bytes` as its address-space limit and return its
/// exit code.
///
/// First, on unix, the core-file size limit is set to zero (soft and hard).
/// On Linux the memory limit is `RLIMIT_AS` (current and maximum both set to
/// `memory_bytes`), set before anything is read. On every other platform no
/// memory limit is set here: a Windows job object and a macOS resident-size watch are
/// later work (spec 6.7), and until then the parent's timeout and output caps
/// are the only bounds there.
///
/// The exit code is 0 after a `done` or an `error` status line, and non-zero
/// when the worker could not do its job at all (the limit could not be set,
/// the request was unreadable, stdout was closed). A killed or aborted worker
/// never writes a status line, which the parent reports as `jq_failed`.
pub fn worker_main(memory_bytes: u64) -> i32 {
    worker_main_with(memory_bytes, false)
}

/// [`worker_main`] with a switch for tests: with `drop_status` the stream ends
/// after the outputs without the final status line.
#[doc(hidden)]
pub fn worker_main_with(memory_bytes: u64, drop_status: bool) -> i32 {
    if worker_setup(memory_bytes).is_err() {
        // Never run a filter without the limits.
        return 3;
    }
    let mut request = Vec::new();
    if std::io::stdin().lock().read_to_end(&mut request).is_err() {
        return 4;
    }
    let Ok((filter, input)) = protocol::decode_request(&request) else {
        return 5;
    };
    drop(request);

    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    let mut write_line = |line: &str| -> std::io::Result<()> {
        out.write_all(line.as_bytes())?;
        out.write_all(b"\n")?;
        out.flush()
    };

    let status = match JqEngine::compile(&filter) {
        Err(e) => status_for(&e),
        Ok(engine) => {
            let mut write_failed = false;
            let result = engine.run_stream(input, &mut |value| match write_line(
                &protocol::encode_output(&value),
            ) {
                Ok(()) => ControlFlow::Continue(()),
                Err(_) => {
                    write_failed = true;
                    ControlFlow::Break(())
                }
            });
            if write_failed {
                // The parent went away or closed the pipe.
                return 6;
            }
            match result {
                Ok(()) => protocol::encode_done(),
                Err(e) => status_for(&e),
            }
        }
    };
    if drop_status {
        return 0;
    }
    match write_line(&status) {
        Ok(()) => 0,
        Err(_) => 6,
    }
}

/// The worker's process limits, set before anything is read: on unix the
/// core-file size limit (soft and hard) is zero, so a crash leaves no core
/// file holding indexed content; on Linux the address-space limit is
/// `memory_bytes`.
#[doc(hidden)]
pub fn worker_setup(memory_bytes: u64) -> std::io::Result<()> {
    disable_core_dumps()?;
    set_memory_limit(memory_bytes)
}

#[cfg(unix)]
fn disable_core_dumps() -> std::io::Result<()> {
    use rustix::process::{setrlimit, Resource, Rlimit};
    setrlimit(
        Resource::Core,
        Rlimit {
            current: Some(0),
            maximum: Some(0),
        },
    )
    .map_err(std::io::Error::from)
}

#[cfg(not(unix))]
fn disable_core_dumps() -> std::io::Result<()> {
    Ok(())
}

/// The most bytes of an error message that go on a status line.
///
/// The parent cannot tell a long output line from a long status line: a line
/// over its cap before any status is read as a cut-short stream. jaq embeds the
/// offending value in its error messages, so a message can be as long as the
/// input. Every error message is therefore cut to this size; with JSON
/// escaping (at most six bytes per byte) a status line stays under 16 KiB,
/// far below the 64 KiB default line cap.
const MAX_STATUS_MESSAGE: usize = 2048;

/// `message` cut to at most `max` bytes at a char boundary, with `...`
/// appended when something was cut.
fn truncate_message(message: &str, max: usize) -> String {
    if message.len() <= max {
        return message.to_string();
    }
    let mut end = max;
    while !message.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}...", &message[..end])
}

fn error_line(kind: ErrorKind, message: &str) -> String {
    let line = protocol::encode_error(kind, &truncate_message(message, MAX_STATUS_MESSAGE));
    debug_assert!(line.len() <= 16 * 1024, "a status line must stay short");
    line
}

fn status_for(error: &JqError) -> String {
    match error {
        JqError::Compile(m) => error_line(ErrorKind::Compile, m),
        JqError::Runtime(m) => error_line(ErrorKind::Runtime, m),
        JqError::Halt(code) => error_line(ErrorKind::Halt, &format!("halt({code}) was called")),
    }
}

#[cfg(target_os = "linux")]
fn set_memory_limit(memory_bytes: u64) -> std::io::Result<()> {
    use rustix::process::{getrlimit, setrlimit, Resource, Rlimit};
    // Never raise a limit this process inherited: a hard limit below
    // `memory_bytes` (a container, a service unit, `ulimit -v`) makes the raise
    // fail with `EPERM`, and the worker would exit before it read the request.
    // The lower of the two applies (capstone r4, PP-1).
    let inherited = getrlimit(Resource::As);
    let lower = |have: Option<u64>| Some(have.map_or(memory_bytes, |h| h.min(memory_bytes)));
    setrlimit(
        Resource::As,
        Rlimit {
            current: lower(inherited.current),
            maximum: lower(inherited.maximum),
        },
    )
    .map_err(std::io::Error::from)
}

#[cfg(not(target_os = "linux"))]
fn set_memory_limit(_memory_bytes: u64) -> std::io::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_messages_are_unchanged() {
        assert_eq!(truncate_message("abc", 3), "abc");
        assert_eq!(truncate_message("", 3), "");
    }

    #[test]
    fn long_messages_are_cut_with_an_ellipsis() {
        assert_eq!(truncate_message("abcdef", 3), "abc...");
    }

    #[test]
    fn a_cut_inside_a_multibyte_char_backs_up_to_the_boundary() {
        // Each char is 3 bytes, so a cut at byte 7 falls inside the third char.
        let message = "€".repeat(1000);
        for max in [7, 8, 9, 2048] {
            let cut = truncate_message(&message, max);
            let body = cut.strip_suffix("...").expect("cut message ends with ...");
            assert!(body.len() <= max, "{max}: {} bytes", body.len());
            assert!(body.len() + 3 > max, "{max}: backed up too far");
            assert!(body.chars().all(|c| c == '€'), "{max}: not whole chars");
        }
    }

    #[test]
    fn every_error_status_line_is_short() {
        let long = "é\"\u{1}".repeat(100_000);
        for e in [JqError::Compile(long.clone()), JqError::Runtime(long)] {
            assert!(status_for(&e).len() <= 16 * 1024);
        }
    }
}
