// Copyright 2026 Costas Kirgoussios
// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
//
// Source-available software. It is NOT open source.
// Licensed under the PolyForm Noncommercial License 1.0.0 (LICENSE) together
// with the additional terms in LICENSE-ADDENDUM (evaluation grant,
// anti-circumvention). See both files at the repository root.

//! Tests for the jq engine: the function allow-list, streaming and `halt`.
//!
//! The first nine tests are ported from upstream's `jq.rs` tests, with
//! `run_stream` collecting into a `Vec`.

use std::collections::BTreeSet;
use std::ops::ControlFlow;
use std::time::{Duration, Instant};

use pore::jq::{
    compile_with_allow, function_names, JqEngine, JqError, ALLOWED_STD_FUNCTIONS,
    EXCLUDED_STD_FUNCTIONS,
};
use serde_json::{json, Value};

fn run(engine: &JqEngine, input: Value) -> Result<Vec<Value>, JqError> {
    let mut out = Vec::new();
    engine.run_stream(input, &mut |v| {
        out.push(v);
        ControlFlow::Continue(())
    })?;
    Ok(out)
}

#[test]
fn compile_valid_filter() {
    let engine = JqEngine::compile(".foo");
    assert!(engine.is_ok());
}

#[test]
fn compile_invalid_filter() {
    let engine = JqEngine::compile(".[invalid syntax!!");
    assert!(matches!(engine, Err(JqError::Compile(_))));
}

#[test]
fn run_identity_filter() {
    let engine = JqEngine::compile(".").unwrap();
    let results = run(&engine, json!({"a": 1, "b": 2})).unwrap();
    assert_eq!(results.len(), 1);
    assert_eq!(results[0], json!({"a": 1, "b": 2}));
}

#[test]
fn run_field_access() {
    let engine = JqEngine::compile(".name").unwrap();
    let results = run(&engine, json!({"name": "pore", "version": "0.2.0"})).unwrap();
    assert_eq!(results, vec![json!("pore")]);
}

#[test]
fn run_array_filter() {
    let engine = JqEngine::compile("[.[] | select(. > 2)]").unwrap();
    let results = run(&engine, json!([1, 2, 3, 4, 5])).unwrap();
    assert_eq!(results, vec![json!([3, 4, 5])]);
}

#[test]
fn run_multiple_outputs() {
    let engine = JqEngine::compile(".[]").unwrap();
    let results = run(&engine, json!([10, 20, 30])).unwrap();
    assert_eq!(results, vec![json!(10), json!(20), json!(30)]);
}

#[test]
fn run_empty_output() {
    let engine = JqEngine::compile("empty").unwrap();
    let results = run(&engine, json!(null)).unwrap();
    assert_eq!(results, Vec::<Value>::new());
}

#[test]
fn run_string_interpolation() {
    let engine = JqEngine::compile(r#""\(.a):\(.b)""#).unwrap();
    let results = run(&engine, json!({"a": "hello", "b": "world"})).unwrap();
    assert_eq!(results, vec![json!("hello:world")]);
}

#[test]
fn run_sort_by() {
    let engine = JqEngine::compile("sort_by(.x)").unwrap();
    let results = run(&engine, json!([{"x": 3}, {"x": 1}, {"x": 2}])).unwrap();
    assert_eq!(results, vec![json!([{"x": 1}, {"x": 2}, {"x": 3}])]);
}

#[test]
fn env_is_undefined() {
    let result = JqEngine::compile("env");
    assert!(
        matches!(result, Err(JqError::Compile(_))),
        "`env` must not compile, got {result:?}"
    );
}

#[test]
fn dollar_env_is_undefined() {
    let result = JqEngine::compile("$ENV");
    assert!(
        matches!(result, Err(JqError::Compile(_))),
        "`$ENV` must not compile, got {result:?}"
    );
}

#[test]
fn halt_is_an_error_not_an_exit() {
    let engine = JqEngine::compile("halt(3)").unwrap();
    let result = run(&engine, json!(null));
    assert!(
        matches!(result, Err(JqError::Halt(3))),
        "`halt(3)` must be Err(Halt(3)), got {result:?}"
    );
    // Reaching this line proves the process was not ended.
}

#[test]
fn sink_break_stops_an_endless_filter() {
    let engine = JqEngine::compile("range(0;1e9)").unwrap();
    let mut seen = 0_usize;
    let start = Instant::now();
    let result = engine.run_stream(json!(null), &mut |_| {
        seen += 1;
        if seen == 5 {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    });
    assert!(result.is_ok(), "a sink break is not an error: {result:?}");
    assert_eq!(seen, 5);
    assert!(
        start.elapsed() < Duration::from_secs(1),
        "stopping must not walk the whole range, took {:?}",
        start.elapsed()
    );
}

#[test]
fn std_function_set_is_exactly_the_allow_list() {
    let provided: BTreeSet<&str> = jaq_std::funs::<jaq_core::data::JustLut<jaq_json::Val>>()
        .map(|f| f.0)
        .collect();
    let excluded: BTreeSet<&str> = EXCLUDED_STD_FUNCTIONS.iter().copied().collect();
    let listed: BTreeSet<&str> = ALLOWED_STD_FUNCTIONS.iter().copied().collect();

    let overlap: Vec<&str> = listed.intersection(&excluded).copied().collect();
    assert!(
        overlap.is_empty(),
        "ALLOWED_STD_FUNCTIONS and EXCLUDED_STD_FUNCTIONS must be disjoint, both hold {overlap:?}"
    );

    let stale: Vec<&str> = excluded.difference(&provided).copied().collect();
    assert!(
        stale.is_empty(),
        "EXCLUDED_STD_FUNCTIONS names functions jaq-std no longer provides: {stale:?}; \
         remove them from the list in src/jq/engine.rs."
    );

    let current: BTreeSet<&str> = provided.difference(&excluded).copied().collect();
    let added: Vec<&str> = current.difference(&listed).copied().collect();
    let removed: Vec<&str> = listed.difference(&current).copied().collect();
    assert!(
        added.is_empty() && removed.is_empty(),
        "jaq-std's native function set changed: added {added:?}, removed {removed:?}. \
         Review each added function for I/O, environment, clock, time-zone or process \
         access before adding it to ALLOWED_STD_FUNCTIONS (or to EXCLUDED_STD_FUNCTIONS) \
         in src/jq/engine.rs; remove names jaq-std dropped."
    );
}

#[test]
fn localtime_is_absent() {
    let result = JqEngine::compile("0 | localtime");
    assert!(
        matches!(result, Err(JqError::Compile(_))),
        "`localtime` must not compile, got {result:?}"
    );
    assert!(!function_names().iter().any(|n| n == "localtime"));
}

#[test]
fn strflocaltime_is_absent() {
    let result = JqEngine::compile(r#"0 | strflocaltime("%Y")"#);
    assert!(
        matches!(result, Err(JqError::Compile(_))),
        "`strflocaltime` must not compile, got {result:?}"
    );
    assert!(!function_names().iter().any(|n| n == "strflocaltime"));
}

#[test]
fn gmtime_and_strftime_still_work() {
    let engine = JqEngine::compile("gmtime | mktime | todate").unwrap();
    assert_eq!(
        run(&engine, json!(0)).unwrap(),
        vec![json!("1970-01-01T00:00:00Z")]
    );
    let engine = JqEngine::compile(r#"strftime("%Y")"#).unwrap();
    assert_eq!(run(&engine, json!(0)).unwrap(), vec![json!("1970")]);
}

#[test]
fn unlisted_std_function_is_absent_at_runtime() {
    // Control: the function works with the full allow-list.
    let full = JqEngine::compile("sqrt").unwrap();
    let control = run(&full, json!(4)).unwrap();
    assert_eq!(control.len(), 1);
    assert_eq!(control[0].as_f64(), Some(2.0));

    let shorter: Vec<&str> = ALLOWED_STD_FUNCTIONS
        .iter()
        .copied()
        .filter(|name| *name != "sqrt")
        .collect();
    assert_eq!(shorter.len() + 1, ALLOWED_STD_FUNCTIONS.len());
    let result = compile_with_allow("sqrt", &shorter);
    assert!(
        matches!(result, Err(JqError::Compile(_))),
        "a name missing from the allow-list must not compile, got {result:?}"
    );
}
