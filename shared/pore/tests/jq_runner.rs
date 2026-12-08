// Copyright 2026 Costas Kirgoussios
// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
//
// Source-available software. It is NOT open source.
// Licensed under the PolyForm Noncommercial License 1.0.0 (LICENSE) together
// with the additional terms in LICENSE-ADDENDUM (evaluation grant,
// anti-circumvention). See both files at the repository root.

//! The jq child process (spec 6.7): the wire protocol, the caps, the kill on a
//! timeout or a cap, and the containment of aborts. The worker is the test
//! helper binary `pore-jq-worker`.

use std::ffi::OsString;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use pore::jq::{run_jq, run_jq_with_child, WorkerCommand};
use pore::limits::JqLimits;
use pore::Code;
use serde_json::{json, Value};

fn worker() -> WorkerCommand {
    WorkerCommand::new(PathBuf::from(env!("CARGO_BIN_EXE_pore-jq-worker")))
}

fn worker_mode(mode: &str) -> WorkerCommand {
    let mut w = worker();
    w.extra_args = vec![OsString::from(mode)];
    w
}

fn limits() -> JqLimits {
    JqLimits::default()
}

/// The child must be gone and reaped: a zombie would still answer signal 0.
#[cfg(unix)]
fn assert_process_gone(pid: Option<u32>) {
    let pid = pid.expect("a child was spawned");
    let pid = rustix::process::Pid::from_raw(pid as i32).expect("a valid pid");
    assert!(
        rustix::process::test_kill_process(pid).is_err(),
        "child {pid:?} is still there (running or not reaped)"
    );
}

#[cfg(not(unix))]
fn assert_process_gone(_pid: Option<u32>) {}

#[test]
fn ported_identity_and_field_filters_work_through_the_child() {
    let l = limits();
    let input = json!({"a": 1, "b": [1, 2, 3]});

    let out = run_jq(&worker(), ".", &input, &l).unwrap();
    assert_eq!(out.outputs, vec![input.clone()]);
    assert!(!out.truncated);

    let out = run_jq(&worker(), ".a", &input, &l).unwrap();
    assert_eq!(out.outputs, vec![json!(1)]);

    let out = run_jq(&worker(), ".b[]", &input, &l).unwrap();
    assert_eq!(out.outputs, vec![json!(1), json!(2), json!(3)]);
    assert!(!out.truncated);

    let out = run_jq(&worker(), ".a, .b", &input, &l).unwrap();
    assert_eq!(out.outputs, vec![json!(1), json!([1, 2, 3])]);
}

#[test]
fn env_is_undefined_in_the_child() {
    let err = run_jq(&worker(), "env", &json!(null), &limits()).unwrap_err();
    assert_eq!(err.code, Code::BadArgument, "{err}");
}

#[test]
fn halt_in_the_child_is_bad_argument_and_the_parent_lives() {
    let err = run_jq(&worker(), "halt(3)", &json!(null), &limits()).unwrap_err();
    assert_eq!(err.code, Code::BadArgument, "{err}");
    // The parent is still here and the next call works.
    let out = run_jq(&worker(), ".", &json!(7), &limits()).unwrap();
    assert_eq!(out.outputs, vec![json!(7)]);
}

#[test]
fn item_cap_gives_truncated_not_jq_failed() {
    let l = JqLimits {
        max_items: 10,
        ..limits()
    };
    let start = Instant::now();
    let (res, pid) = run_jq_with_child(&worker(), "range(0;1000000)", &json!(null), &l);
    let elapsed = start.elapsed();
    let out = res.unwrap();
    assert_eq!(out.outputs.len(), 10);
    assert_eq!(out.outputs[9], json!(9));
    assert!(out.truncated);
    assert!(
        elapsed < Duration::from_secs(5),
        "the child must be killed at the cap, took {elapsed:?}"
    );
    assert_process_gone(pid);
}

#[test]
fn byte_cap_gives_valid_json_and_truncated() {
    let l = JqLimits {
        max_bytes: 5000,
        ..limits()
    };
    let out = run_jq(&worker(), "range(0;100) | \"x\" * 1000", &json!(null), &l).unwrap();
    assert!(out.truncated);
    assert!(!out.outputs.is_empty() && out.outputs.len() < 100);
    for v in &out.outputs {
        let text = serde_json::to_string(v).unwrap();
        let back: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(&back, v);
        assert_eq!(v.as_str().map(str::len), Some(1000));
    }
}

#[test]
fn over_long_line_is_discarded_and_truncated() {
    let l = JqLimits {
        max_line_bytes: 65_536,
        ..limits()
    };
    let out = run_jq(&worker(), "1, (\"x\" * 70000), 2", &json!(null), &l).unwrap();
    assert!(out.truncated);
    // The value before the long line is kept, the long line and everything
    // after it are not returned, and nothing partial is repaired.
    assert_eq!(out.outputs, vec![json!(1)]);
}

#[test]
fn until_false_is_stopped_by_the_timeout() {
    let l = JqLimits {
        timeout: Duration::from_secs(1),
        ..limits()
    };
    let start = Instant::now();
    let (res, pid) = run_jq_with_child(&worker(), "until(false;.)", &json!(null), &l);
    let elapsed = start.elapsed();
    assert_eq!(res.unwrap_err().code, Code::Timeout);
    assert!(
        elapsed < Duration::from_secs(4),
        "took {elapsed:?} for a 1 s timeout"
    );
    assert_process_gone(pid);
}

#[test]
fn loop_that_writes_nothing_after_the_cap_is_still_killed() {
    let l = JqLimits {
        max_items: 10,
        ..limits()
    };
    let start = Instant::now();
    let (res, pid) = run_jq_with_child(
        &worker(),
        "(range(0;1000), (until(false;.) | empty))",
        &json!(null),
        &l,
    );
    let elapsed = start.elapsed();
    let out = res.unwrap();
    assert!(out.truncated);
    assert_eq!(out.outputs.len(), 10);
    assert!(
        elapsed < Duration::from_secs(4),
        "the parent must not wait for a closed pipe, took {elapsed:?}"
    );
    assert_process_gone(pid);
}

#[test]
fn stack_overflow_is_contained() {
    // Measured: the child aborts with SIGABRT (exit 134); the parent lives.
    let (res, pid) = run_jq_with_child(&worker(), "def f:[f];f", &json!(null), &limits());
    assert_eq!(res.unwrap_err().code, Code::JqFailed);
    assert_process_gone(pid);
}

#[cfg(target_os = "linux")]
#[test]
fn memory_limit_stops_a_huge_allocation() {
    let l = JqLimits {
        memory_bytes: 256 * 1024 * 1024,
        timeout: Duration::from_secs(20),
        ..limits()
    };
    let start = Instant::now();
    let err = run_jq(&worker(), "[range(0;1e9)] | length", &json!(null), &l).unwrap_err();
    let elapsed = start.elapsed();
    assert_eq!(err.code, Code::JqFailed, "{err}");
    assert!(
        elapsed < Duration::from_secs(15),
        "took {elapsed:?}, the limit should stop it early"
    );
}

#[test]
fn early_child_exit_with_a_large_input_is_jq_failed_not_a_panic() {
    let l = JqLimits {
        max_input_bytes: 2 * 1024 * 1024,
        ..limits()
    };
    let input = Value::String("y".repeat(800_000));
    let start = Instant::now();
    let err = run_jq(&worker_mode("--test-exit-early"), ".", &input, &l).unwrap_err();
    let elapsed = start.elapsed();
    assert_eq!(err.code, Code::JqFailed, "{err}");
    assert!(
        elapsed < Duration::from_secs(3),
        "took {elapsed:?}, the writer's broken pipe must not hang"
    );
}

#[test]
fn status_line_then_stall_is_killed_at_the_timeout() {
    let l = JqLimits {
        timeout: Duration::from_secs(1),
        ..limits()
    };
    let start = Instant::now();
    let (res, pid) = run_jq_with_child(
        &worker_mode("--test-stall-after-status"),
        ".",
        &json!(1),
        &l,
    );
    let elapsed = start.elapsed();
    assert_eq!(res.unwrap_err().code, Code::Timeout);
    assert!(
        elapsed < Duration::from_secs(4),
        "took {elapsed:?} for a 1 s timeout"
    );
    assert_process_gone(pid);
}

#[cfg(target_os = "linux")]
fn thread_count() -> usize {
    std::fs::read_dir("/proc/self/task").unwrap().count()
}

#[cfg(target_os = "linux")]
#[test]
fn fast_calls_do_not_leak_threads() {
    // Run under nextest (one process per test), so no other test's threads
    // are counted.
    let before = thread_count();
    for i in 0..30 {
        let out = run_jq(&worker(), ".", &json!(i), &limits()).unwrap();
        assert_eq!(out.outputs, vec![json!(i)]);
    }
    let after = thread_count();
    assert!(after <= before + 1, "threads grew from {before} to {after}");
}

#[test]
fn input_over_64kb_does_not_deadlock() {
    let l = JqLimits {
        max_input_bytes: 1024 * 1024,
        ..limits()
    };
    let input = Value::String("z".repeat(200_000));
    let start = Instant::now();
    let out = run_jq(&worker(), ".|length", &input, &l).unwrap();
    assert_eq!(out.outputs, vec![json!(200_000)]);
    assert!(start.elapsed() < Duration::from_secs(5));
}

#[test]
fn filter_and_input_caps_are_too_large() {
    // No process may be started: the worker path does not exist, so a spawn
    // would give a different code.
    let missing = WorkerCommand::new(PathBuf::from("/nonexistent/pore-jq-worker"));
    let l = JqLimits {
        max_filter_bytes: 16,
        max_input_bytes: 32,
        ..limits()
    };
    let err = run_jq(&missing, &"1+".repeat(20), &json!(null), &l).unwrap_err();
    assert_eq!(err.code, Code::TooLarge, "{err}");
    let big = Value::String("q".repeat(100));
    let err = run_jq(&missing, ".", &big, &l).unwrap_err();
    assert_eq!(err.code, Code::TooLarge, "{err}");
}

#[test]
fn a_filter_output_equal_to_a_status_line_is_still_an_output() {
    let out = run_jq(
        &worker(),
        r#"{"s":"done"}, {"o":1}, {"s":"error","kind":"runtime","message":"x"}"#,
        &json!(null),
        &limits(),
    )
    .unwrap();
    assert_eq!(
        out.outputs,
        vec![
            json!({"s": "done"}),
            json!({"o": 1}),
            json!({"s": "error", "kind": "runtime", "message": "x"}),
        ]
    );
    assert!(!out.truncated);
}

/// The child starts with an empty environment (spec 14: nothing of the server's
/// environment reaches the filter's process).
#[test]
fn the_child_does_not_inherit_the_parent_environment() {
    std::env::set_var("PORE_TEST_LEAK", "1");
    let out = run_jq(
        &worker_mode("--test-refuse-leaked-env"),
        ".",
        &json!(5),
        &limits(),
    );
    std::env::remove_var("PORE_TEST_LEAK");
    let out = out.expect("the worker saw the parent's environment");
    assert_eq!(out.outputs, vec![json!(5)]);
}

#[test]
fn a_stream_without_a_status_line_is_jq_failed() {
    let err = run_jq(
        &worker_mode("--test-drop-status"),
        "1, 2",
        &json!(null),
        &limits(),
    )
    .unwrap_err();
    assert_eq!(err.code, Code::JqFailed, "{err}");
}

/// A crashing worker must not leave a core file that holds indexed content:
/// the worker sets the core-file size limit to zero (soft and hard) at start.
#[cfg(unix)]
#[test]
fn worker_disables_core_dumps() {
    let w = worker_mode("--test-report-core-limit");
    let out = std::process::Command::new(&w.program)
        .args(&w.args)
        .arg(limits().memory_bytes.to_string())
        .args(&w.extra_args)
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert!(out.status.success(), "{:?}", out.status);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "core current=Some(0) maximum=Some(0)"
    );
}

#[test]
fn long_error_message_is_bad_argument_not_truncated() {
    // jaq puts the offending value into its error message: a 100 000 char
    // string gives a message longer than the line cap. That must stay an
    // error, never a truncated success.
    let input = json!({"a": "x".repeat(100_000)});
    let err = run_jq(&worker(), ".a | keys", &input, &limits()).unwrap_err();
    assert_eq!(err.code, Code::BadArgument, "{err}");
    assert!(
        err.message.len() <= 2_200,
        "the error message must be capped, it has {} bytes",
        err.message.len()
    );
}

#[test]
fn long_error_after_outputs_is_still_bad_argument() {
    let input = json!({"a": "x".repeat(100_000)});
    let err = run_jq(&worker(), "1, (.a | keys)", &input, &limits()).unwrap_err();
    assert_eq!(err.code, Code::BadArgument, "{err}");
}

#[test]
fn huge_timeout_does_not_panic() {
    let l = JqLimits {
        timeout: Duration::MAX,
        ..limits()
    };
    let out = run_jq(&worker(), "1", &json!(null), &l).unwrap();
    assert_eq!(out.outputs, vec![json!(1)]);
}

/// Capstone r4, MG-1: a worker that writes its status line, closes stdout and
/// then does not exit is killed at the timeout. This is the only test that
/// reaches the wait for the child after a status line (`exited_before`).
#[cfg(unix)]
#[test]
fn status_line_then_closed_stdout_and_stall_is_killed_at_the_timeout() {
    let l = JqLimits {
        timeout: Duration::from_secs(1),
        ..limits()
    };
    let start = Instant::now();
    let (res, pid) = run_jq_with_child(
        &worker_mode("--test-close-stdout-then-stall"),
        ".",
        &json!(1),
        &l,
    );
    let elapsed = start.elapsed();
    assert_eq!(res.unwrap_err().code, Code::Timeout);
    assert!(
        elapsed < Duration::from_secs(4),
        "took {elapsed:?} for a 1 s timeout"
    );
    assert_process_gone(pid);
}

/// Capstone r4, PP-1: a worker that inherited a hard address-space limit below
/// `memory_bytes` must keep the lower limit, not fail with `EPERM`.
#[cfg(target_os = "linux")]
#[test]
fn a_tighter_inherited_address_space_limit_is_kept_not_fatal() {
    let w = WorkerCommand {
        program: PathBuf::from("sh"),
        args: vec![
            OsString::from("-c"),
            OsString::from("ulimit -v 4194304 && exec \"$0\" \"$@\""),
            OsString::from(env!("CARGO_BIN_EXE_pore-jq-worker")),
            OsString::from("--jq-worker"),
        ],
        extra_args: Vec::new(),
    };
    let l = JqLimits {
        memory_bytes: 8 * 1024 * 1024 * 1024,
        ..limits()
    };
    let out = run_jq(&w, ".", &json!(1), &l).expect("the worker must start");
    assert_eq!(out.outputs, vec![json!(1)]);
}

/// Capstone r10 test audit, CA-1: a line that is neither an output nor a status, and an
/// output after the status line, are protocol breaks, `jq_failed`, not a silent success.
#[test]
fn a_line_that_is_not_a_message_is_jq_failed() {
    let err = run_jq(
        &worker_mode("--test-garbage-line"),
        ".",
        &json!(null),
        &limits(),
    )
    .unwrap_err();
    assert_eq!(err.code, Code::JqFailed, "{err}");
    assert!(err.message.contains("protocol"), "{err}");
}

#[test]
fn an_output_after_the_status_line_is_jq_failed() {
    let err = run_jq(
        &worker_mode("--test-output-after-status"),
        ".",
        &json!(null),
        &limits(),
    )
    .unwrap_err();
    assert_eq!(err.code, Code::JqFailed, "{err}");
    assert!(err.message.contains("protocol"), "{err}");
}
