// Copyright 2026 Costas Kirgoussios
// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
//
// Source-available software. It is NOT open source.
// Licensed under the PolyForm Noncommercial License 1.0.0 (LICENSE) together
// with the additional terms in LICENSE-ADDENDUM (evaluation grant,
// anti-circumvention). See both files at the repository root.

//! The parent side of the jq child process (spec 6.7).
//!
//! Thread and process discipline, one design on every platform:
//!
//! - The calling thread owns the [`Child`]. Nothing else ever signals, waits
//!   for or reaps it, so no late kill can reach a recycled pid and no `Child`
//!   moves between threads.
//! - A writer thread writes the request and ignores a broken pipe (the worker
//!   may exit before it has read everything).
//! - A reader thread reads stdout with a line-length cap and sends each line,
//!   a too-long marker or the end of the stream over a bounded channel.
//! - The calling thread loops on `recv_timeout` against the call's deadline.
//!   When the loop ends without a status line (a cap, the timeout, the end of
//!   the stream) it kills the child at once; it does not wait for a closed
//!   pipe, which a filter that loops without writing would never give. After a
//!   status line it waits for the end of the stream and for the exit, both
//!   within the same deadline, and kills the child if they do not come.
//! - Then it reaps the child and joins both helper threads. A dead child has
//!   closed its pipes, so both threads end.

use std::ffi::OsString;
use std::io::{BufRead, Read, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::thread;
use std::time::{Duration, Instant};

use super::protocol::{self, ErrorKind, Line};
use crate::error::{Code, PoreError, Result};
use crate::limits::JqLimits;

/// How the worker is started: `program`, `args`, the memory limit as a number,
/// then `extra_args`.
#[derive(Debug, Clone)]
pub struct WorkerCommand {
    pub program: PathBuf,
    pub args: Vec<OsString>,
    /// Appended after the memory limit. A test uses it to select a mode of its
    /// helper binary without touching the process environment.
    #[doc(hidden)]
    pub extra_args: Vec<OsString>,
}

impl WorkerCommand {
    /// The current executable started with `--jq-worker`; a front's `main`
    /// must dispatch that argument to `worker_main` first.
    pub fn current_exe() -> std::io::Result<WorkerCommand> {
        Ok(WorkerCommand::new(std::env::current_exe()?))
    }

    /// `program` started with `--jq-worker`.
    pub fn new(program: PathBuf) -> WorkerCommand {
        WorkerCommand {
            program,
            args: vec![OsString::from("--jq-worker")],
            extra_args: Vec::new(),
        }
    }
}

/// The outputs of a filter. `truncated` is true when a cap cut the stream
/// short; the cut is always between outputs, so every value is whole.
#[derive(Debug, Clone, PartialEq)]
pub struct JqOutcome {
    pub outputs: Vec<serde_json::Value>,
    pub truncated: bool,
}

/// Run `filter` over `input` in a child process under the limits.
///
/// - A filter over `max_filter_bytes` or a serialized input over
///   `max_input_bytes` is `TooLarge`, before any process starts.
/// - The byte cap counts wire bytes: each output costs its JSON plus 7 bytes
///   (`{"o":` and `}`, plus the newline).
/// - More than `max_items` outputs, more than `max_bytes` of output lines or a
///   line over `max_line_bytes` kill the child at once and return the outputs
///   so far with `truncated`. `truncated` is set only when something was cut:
///   a stream of exactly `max_items` outputs is complete. The flip side: a
///   filter that writes exactly the cap and then loops without writing never
///   shows an output beyond it, so it ends as `Timeout`, not as `truncated`.
/// - Running past `timeout` kills the child: `Timeout`.
/// - A compile or runtime error, or `halt`, is `BadArgument` with the message.
/// - A stream that ends without a status line, which the parent did not stop
///   (abort, out of memory, a signal), or a malformed line is `JqFailed`.
///
/// Nesting deeper than about 126 levels in the input or in an output ends as
/// `JqFailed`: `serde_json` stops at 128 levels of recursion and the wire wraps
/// the value one level deeper (measured: a 127-deep input makes the worker
/// exit with status 5, a 127-deep output gives "recursion limit exceeded").
///
/// The child is always reaped and both helper threads are joined before this
/// returns.
pub fn run_jq(
    worker: &WorkerCommand,
    filter: &str,
    input: &serde_json::Value,
    limits: &JqLimits,
) -> Result<JqOutcome> {
    run_jq_with_child(worker, filter, input, limits).0
}

/// [`run_jq`] that also returns the pid of the child, `None` when no child was
/// started. A test checks that the pid is gone (reaped) afterwards.
#[doc(hidden)]
pub fn run_jq_with_child(
    worker: &WorkerCommand,
    filter: &str,
    input: &serde_json::Value,
    limits: &JqLimits,
) -> (Result<JqOutcome>, Option<u32>) {
    // A timeout too large for `Instant` (`Duration::MAX`) means "no timeout in
    // practice": clamp instead of panicking.
    let now = Instant::now();
    let deadline = now
        .checked_add(limits.timeout)
        .or_else(|| now.checked_add(Duration::from_secs(100 * 365 * 24 * 3600)))
        .unwrap_or(now);

    if filter.len() > limits.max_filter_bytes {
        return (
            Err(PoreError::new(
                Code::TooLarge,
                format!(
                    "the jq filter is {} bytes, the limit is {}",
                    filter.len(),
                    limits.max_filter_bytes
                ),
            )),
            None,
        );
    }
    let input_json = match serde_json::to_vec(input) {
        Ok(bytes) => bytes,
        Err(e) => {
            return (
                Err(PoreError::new(
                    Code::Internal,
                    format!("the jq input cannot be serialized: {e}"),
                )),
                None,
            )
        }
    };
    if input_json.len() > limits.max_input_bytes {
        return (
            Err(PoreError::new(
                Code::TooLarge,
                format!(
                    "the jq input is {} bytes, the limit is {}",
                    input_json.len(),
                    limits.max_input_bytes
                ),
            )),
            None,
        );
    }
    let request = protocol::encode_request(filter, &input_json);
    drop(input_json);

    let mut command = Command::new(&worker.program);
    command
        .args(&worker.args)
        .arg(limits.memory_bytes.to_string())
        .args(&worker.extra_args)
        // The filter's process gets none of the server's environment; a later
        // function that reads the environment would otherwise see its variables.
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    // Windows cannot start a process without `SystemRoot`.
    #[cfg(windows)]
    if let Some(root) = std::env::var_os("SystemRoot") {
        command.env("SystemRoot", root);
    }
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(e) => {
            return (
                Err(PoreError::new(
                    Code::Internal,
                    format!("the jq worker could not be started: {e}"),
                )),
                None,
            )
        }
    };
    let pid = child.id();
    #[cfg(windows)]
    let _job = match proc_guard::JobObject::with_memory_limit(limits.memory_bytes)
        .and_then(|job| job.assign(&child).map(|()| job))
    {
        Ok(job) => job,
        Err(e) => {
            let _ = child.kill();
            let _ = child.wait();
            return (
                Err(PoreError::new(
                    Code::Internal,
                    format!("the jq worker memory limit could not be applied: {e}"),
                )),
                Some(pid),
            );
        }
    };
    #[cfg(target_os = "macos")]
    let macos_watch = MacosRssWatch::spawn(pid, limits.memory_bytes);
    let outcome = drive(&mut child, request, deadline, limits);
    #[cfg(target_os = "macos")]
    macos_watch.stop();
    (outcome, Some(pid))
}

#[cfg(target_os = "macos")]
struct MacosRssWatch {
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

#[cfg(target_os = "macos")]
impl MacosRssWatch {
    fn spawn(pid: u32, limit_bytes: usize) -> Self {
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stop_flag = std::sync::Arc::clone(&stop);
        let handle = std::thread::spawn(move || {
            let limit_kb = (limit_bytes / 1024) as u64;
            while !stop_flag.load(std::sync::atomic::Ordering::Relaxed) {
                if let Ok(out) = Command::new("ps")
                    .args(["-o", "rss=", "-p", &pid.to_string()])
                    .output()
                {
                    if let Ok(s) = std::str::from_utf8(&out.stdout) {
                        if let Ok(rss_kb) = s.trim().parse::<u64>() {
                            if rss_kb > limit_kb {
                                let _ =
                                    Command::new("kill").args(["-9", &pid.to_string()]).status();
                                break;
                            }
                        }
                    }
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        });
        Self {
            stop,
            handle: Some(handle),
        }
    }

    fn stop(mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

/// How the exchange ended, before it is mapped to a result.
enum End {
    /// A `done` status line, then the end of the stream.
    Done,
    /// An `error` status line, then the end of the stream.
    Error { kind: ErrorKind, message: String },
    /// The parent stopped the stream at a cap.
    Capped,
    /// The deadline passed.
    TimedOut,
    /// The stream ended without a status line.
    NoStatus,
    /// A line that is not part of the wire.
    Protocol(String),
}

impl End {
    /// A completed stream: the worker has said everything it will say.
    fn is_status(&self) -> bool {
        matches!(self, End::Done | End::Error { .. })
    }
}

/// What the reader thread sends.
#[derive(Debug, PartialEq)]
enum Msg {
    Line(Vec<u8>),
    TooLong,
    Eof,
}

fn drive(
    child: &mut Child,
    request: Vec<u8>,
    deadline: Instant,
    limits: &JqLimits,
) -> Result<JqOutcome> {
    let (stdin, stdout) = match (child.stdin.take(), child.stdout.take()) {
        (Some(stdin), Some(stdout)) => (stdin, stdout),
        _ => {
            reap(child);
            return Err(PoreError::new(Code::Internal, "the jq worker has no pipes"));
        }
    };

    let (tx, rx) = mpsc::sync_channel::<Msg>(16);
    let max_line = limits.max_line_bytes;
    let reader = match thread::Builder::new()
        .name("pore-jq-reader".into())
        .spawn(move || read_lines(stdout, max_line, tx))
    {
        Ok(handle) => handle,
        Err(e) => {
            drop(stdin);
            reap(child);
            return Err(thread_error(e));
        }
    };
    let writer = match thread::Builder::new()
        .name("pore-jq-writer".into())
        .spawn(move || write_request(stdin, request))
    {
        Ok(handle) => handle,
        Err(e) => {
            reap(child);
            drop(rx);
            let _ = reader.join();
            return Err(thread_error(e));
        }
    };

    let (outputs, mut end) = collect(&rx, deadline, limits);
    drop(rx);
    if end.is_status() && !exited_before(child, deadline) {
        end = End::TimedOut;
    }
    let exit = if end.is_status() {
        child.wait()
    } else {
        let _ = child.kill();
        child.wait()
    };
    let _ = writer.join();
    let _ = reader.join();

    match end {
        End::Done => Ok(JqOutcome {
            outputs,
            truncated: false,
        }),
        End::Capped => Ok(JqOutcome {
            outputs,
            truncated: true,
        }),
        End::Error { kind, message } => Err(PoreError::new(
            Code::BadArgument,
            format!("jq {} error: {message}", kind.as_str()),
        )),
        End::TimedOut => Err(PoreError::new(
            Code::Timeout,
            format!("jq did not finish within {} ms", limits.timeout.as_millis()),
        )),
        End::NoStatus => Err(PoreError::new(
            Code::JqFailed,
            match exit {
                Ok(status) => format!("the jq worker ended without a result ({status})"),
                Err(e) => format!("the jq worker ended without a result ({e})"),
            },
        )),
        End::Protocol(message) => Err(PoreError::new(
            Code::JqFailed,
            format!("the jq worker broke the protocol: {message}"),
        )),
    }
}

fn thread_error(e: std::io::Error) -> PoreError {
    PoreError::new(
        Code::Internal,
        format!("a jq helper thread could not be started: {e}"),
    )
}

/// Kill and reap, for the paths where no helper thread exists yet.
fn reap(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

/// Wait for the child to exit until `deadline`; true when it has exited. Only
/// used after the status line and the end of the stream, so the exit is
/// normally immediate.
fn exited_before(child: &mut Child, deadline: Instant) -> bool {
    loop {
        match child.try_wait() {
            Ok(Some(_)) | Err(_) => return true,
            Ok(None) => {
                if Instant::now() >= deadline {
                    return false;
                }
                thread::sleep(Duration::from_millis(1));
            }
        }
    }
}

/// Write the request and close stdin. A broken pipe (the worker exited early)
/// and any other write error end the thread quietly: the result is decided by
/// what the worker's stream shows.
fn write_request(mut stdin: std::process::ChildStdin, request: Vec<u8>) {
    let _ = stdin.write_all(&request);
    let _ = stdin.flush();
}

/// Read lines of at most `max_line` bytes (without the newline) and send them.
/// A longer line sends `TooLong` and ends the thread; so does the end of the
/// stream, which discards a last line that has no newline.
fn read_lines<R: Read>(reader: R, max_line: usize, tx: SyncSender<Msg>) {
    let mut reader = std::io::BufReader::with_capacity(8192, reader);
    let mut line: Vec<u8> = Vec::new();
    loop {
        let buf = match reader.fill_buf() {
            Ok(buf) => buf,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => {
                let _ = tx.send(Msg::Eof);
                return;
            }
        };
        if buf.is_empty() {
            let _ = tx.send(Msg::Eof);
            return;
        }
        match buf.iter().position(|&b| b == b'\n') {
            Some(i) => {
                if line.len() + i > max_line {
                    let _ = tx.send(Msg::TooLong);
                    return;
                }
                line.extend_from_slice(&buf[..i]);
                reader.consume(i + 1);
                if tx.send(Msg::Line(std::mem::take(&mut line))).is_err() {
                    return;
                }
            }
            None => {
                let n = buf.len();
                if line.len() + n > max_line {
                    let _ = tx.send(Msg::TooLong);
                    return;
                }
                line.extend_from_slice(buf);
                reader.consume(n);
            }
        }
    }
}

/// Receive lines until the stream is complete, a cap is hit, the deadline
/// passes or the wire is broken.
fn collect(
    rx: &Receiver<Msg>,
    deadline: Instant,
    limits: &JqLimits,
) -> (Vec<serde_json::Value>, End) {
    let mut outputs = Vec::new();
    let mut bytes = 0usize;
    let mut status: Option<End> = None;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let msg = match rx.recv_timeout(remaining) {
            Ok(msg) => msg,
            Err(RecvTimeoutError::Timeout) => return (outputs, End::TimedOut),
            Err(RecvTimeoutError::Disconnected) => Msg::Eof,
        };
        match (msg, status.is_some()) {
            (Msg::Eof, true) => return (outputs, status.take().expect("status is set")),
            (Msg::Eof, false) => return (outputs, End::NoStatus),
            (Msg::TooLong, false) => return (outputs, End::Capped),
            (Msg::TooLong, true) | (Msg::Line(_), true) => {
                return (
                    outputs,
                    End::Protocol("output after the status line".to_string()),
                )
            }
            (Msg::Line(line), false) => match protocol::decode_line(&line) {
                Err(message) => return (outputs, End::Protocol(message)),
                Ok(Line::Output(value)) => {
                    if outputs.len() >= limits.max_items
                        || bytes.saturating_add(line.len() + 1) > limits.max_bytes
                    {
                        return (outputs, End::Capped);
                    }
                    bytes += line.len() + 1;
                    outputs.push(value);
                }
                Ok(Line::Done) => status = Some(End::Done),
                Ok(Line::Error { kind, message }) => status = Some(End::Error { kind, message }),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Everything `read_lines` sends for `bytes`.
    fn lines(bytes: &[u8], max_line: usize) -> Vec<Msg> {
        let (tx, rx) = mpsc::sync_channel(64);
        read_lines(std::io::Cursor::new(bytes.to_vec()), max_line, tx);
        rx.try_iter().collect()
    }

    #[test]
    fn a_line_of_exactly_the_cap_is_delivered() {
        assert_eq!(
            lines(b"0123456789\n", 10),
            vec![Msg::Line(b"0123456789".to_vec()), Msg::Eof]
        );
    }

    #[test]
    fn a_line_one_over_the_cap_is_too_long() {
        assert_eq!(lines(b"01234567890\nnext\n", 10), vec![Msg::TooLong]);
    }

    #[test]
    fn a_long_partial_line_without_newline_is_too_long() {
        assert_eq!(lines(b"01234567890", 10), vec![Msg::TooLong]);
    }

    #[test]
    fn a_final_line_without_newline_is_discarded() {
        assert_eq!(
            lines(b"ab\ncd", 10),
            vec![Msg::Line(b"ab".to_vec()), Msg::Eof]
        );
    }

    #[test]
    fn a_line_spanning_several_buffer_fills_is_delivered_whole() {
        // The reader's buffer is 8 KiB: this line needs three fills.
        let mut input = vec![b'x'; 20_000];
        input.push(b'\n');
        assert_eq!(
            lines(&input, 65_536),
            vec![Msg::Line(vec![b'x'; 20_000]), Msg::Eof]
        );
    }
}
