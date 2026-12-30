// Copyright 2026 Costas Kirgoussios
// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
//
// Source-available software. It is NOT open source.
// Licensed under the PolyForm Noncommercial License 1.0.0 (LICENSE) together
// with the additional terms in LICENSE-ADDENDUM (evaluation grant,
// anti-circumvention). See both files at the repository root.

//! Test helper: the jq worker as a front would start it,
//! `pore-jq-worker --jq-worker <memory_bytes> [mode]`. A plain `fn main`, so
//! the memory limit is set before anything else runs. The optional mode is a
//! test hook:
//!
//! - `--test-drop-status`: the stream ends after the outputs, with no status.
//! - `--test-exit-early`: exit at once without reading stdin.
//! - `--test-report-core-limit`: run the worker's setup, print the core-file
//!   size limit that results and exit (unix).
//! - `--test-refuse-leaked-env`: exit with status 7 when the variable
//!   `PORE_TEST_LEAK` is set, otherwise run as the normal worker.
//! - `--test-stall-after-status`: read the request, write a `done` status
//!   line, then sleep with stdout open.
//! - `--test-garbage-line`: read the request, write a line that is neither an
//!   output nor a status, and exit 0.
//! - `--test-output-after-status`: read the request, write a `done` status line and
//!   then an output line, and exit 0.
//! - `--test-close-stdout-then-stall` (unix): the same, but stdout is closed
//!   before the sleep, so the parent sees the end of the stream and a worker that
//!   does not exit.

use std::io::{Read, Write};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let Some(memory_bytes) = args.get(2).and_then(|n| n.parse::<u64>().ok()) else {
        eprintln!("usage: pore-jq-worker --jq-worker <memory_bytes> [mode]");
        std::process::exit(2);
    };
    match args.get(3).map(String::as_str) {
        None => std::process::exit(pore::jq::worker_main(memory_bytes)),
        Some("--test-drop-status") => {
            std::process::exit(pore::jq::worker_main_with(memory_bytes, true))
        }
        Some("--test-exit-early") => std::process::exit(0),
        Some("--test-refuse-leaked-env") => {
            if std::env::var_os("PORE_TEST_LEAK").is_some() {
                std::process::exit(7);
            }
            std::process::exit(pore::jq::worker_main(memory_bytes))
        }
        #[cfg(unix)]
        Some("--test-report-core-limit") => {
            if pore::jq::worker_setup(memory_bytes).is_err() {
                std::process::exit(3);
            }
            let limit = rustix::process::getrlimit(rustix::process::Resource::Core);
            println!(
                "core current={:?} maximum={:?}",
                limit.current, limit.maximum
            );
        }
        Some("--test-garbage-line") => {
            let mut request = Vec::new();
            let _ = std::io::stdin().lock().read_to_end(&mut request);
            let mut out = std::io::stdout().lock();
            out.write_all(b"this is not json\n").expect("write line");
            out.flush().expect("flush");
            std::process::exit(0);
        }
        Some("--test-output-after-status") => {
            let mut request = Vec::new();
            let _ = std::io::stdin().lock().read_to_end(&mut request);
            let mut out = std::io::stdout().lock();
            out.write_all(b"{\"s\":\"done\"}\n{\"o\":1}\n")
                .expect("write lines");
            out.flush().expect("flush");
            std::process::exit(0);
        }
        Some("--test-stall-after-status") => {
            let mut request = Vec::new();
            let _ = std::io::stdin().lock().read_to_end(&mut request);
            let mut out = std::io::stdout().lock();
            out.write_all(b"{\"s\":\"done\"}\n").expect("write status");
            out.flush().expect("flush status");
            loop {
                std::thread::sleep(std::time::Duration::from_secs(60));
            }
        }
        #[cfg(unix)]
        Some("--test-close-stdout-then-stall") => {
            use std::os::fd::{FromRawFd, OwnedFd};
            let mut request = Vec::new();
            let _ = std::io::stdin().lock().read_to_end(&mut request);
            {
                let mut out = std::io::stdout().lock();
                out.write_all(b"{\"s\":\"done\"}\n").expect("write status");
                out.flush().expect("flush status");
            }
            // SAFETY: fd 1 is stdout, owned by this process and not used again.
            drop(unsafe { OwnedFd::from_raw_fd(1) });
            loop {
                std::thread::sleep(std::time::Duration::from_secs(60));
            }
        }
        Some(other) => {
            eprintln!("unknown mode {other}");
            std::process::exit(2);
        }
    }
}
