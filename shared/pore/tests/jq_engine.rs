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

#[test]
fn data_import_is_a_compile_error_not_a_panic() {
    // No catch_unwind on purpose: a panic fails the test.
    for filter in [r#"import "a" as $d; $d"#, r#"import "a" as $d; ."#] {
        let result = JqEngine::compile(filter);
        assert!(
            matches!(result, Err(JqError::Compile(_))),
            "`{filter}` must be a compile error, got {result:?}"
        );
    }
}

#[test]
fn include_is_a_compile_error() {
    let result = JqEngine::compile(r#"include "a"; ."#);
    assert!(
        matches!(result, Err(JqError::Compile(_))),
        "`include` must be a compile error, got {result:?}"
    );
}

#[test]
fn io_capable_names_do_not_compile() {
    let names = [
        "input",
        "inputs",
        "input_filename",
        "$ENV",
        "$__loc__",
        "$__prog_args",
        "env",
        "localtime",
        "strflocaltime",
        "modulemeta",
        "get_search_list",
        "input_line_number",
        "$ENV.PATH",
        "env.PATH",
        "now | localtime",
        "0 | strflocaltime(\"%Y\")",
    ];
    let compiled: Vec<&str> = names
        .into_iter()
        .filter(|f| JqEngine::compile(f).is_ok())
        .collect();
    assert!(
        compiled.is_empty(),
        "these I/O-capable filters compile and must not: {compiled:?}"
    );
}

#[test]
fn runtime_error_is_runtime() {
    let engine = JqEngine::compile(r#"error("x")"#).unwrap();
    let result = run(&engine, json!(null));
    assert!(
        matches!(result, Err(JqError::Runtime(_))),
        "`error(\"x\")` must be Runtime, got {result:?}"
    );
}

#[test]
fn outputs_before_a_halt_are_delivered() {
    let engine = JqEngine::compile("1, halt_error(5)").unwrap();
    let mut out = Vec::new();
    let result = engine.run_stream(json!(null), &mut |v| {
        out.push(v);
        ControlFlow::Continue(())
    });
    assert_eq!(out, vec![json!(1)]);
    assert!(
        matches!(result, Err(JqError::Halt(5))),
        "expected Err(Halt(5)), got {result:?}"
    );
}

#[test]
fn halt_inside_try_still_halts() {
    let engine = JqEngine::compile("try halt(4)").unwrap();
    let result = run(&engine, json!(null));
    assert!(
        matches!(result, Err(JqError::Halt(4))),
        "`try halt(4)` must still halt, got {result:?}"
    );
}

#[test]
fn non_json_output_is_a_runtime_error_not_a_panic() {
    for filter in ["nan", "[nan]"] {
        let engine = JqEngine::compile(filter).unwrap();
        let result = run(&engine, json!(null));
        assert!(
            matches!(result, Err(JqError::Runtime(_))),
            "`{filter}` must be Runtime, got {result:?}"
        );
    }
}

#[test]
fn function_names_are_sorted_and_unique() {
    let names = function_names();
    let mut expected = names.clone();
    expected.sort();
    expected.dedup();
    assert_eq!(names, expected);
    assert!(!names.is_empty());
}

#[test]
fn jaq_core_natives_are_pinned() {
    let current: BTreeSet<&str> = jaq_core::funs::<jaq_core::data::JustLut<jaq_json::Val>>()
        .map(|f| f.0)
        .collect();
    let pinned: BTreeSet<&str> = CORE_NATIVES.iter().copied().collect();
    let added: Vec<&str> = current.difference(&pinned).copied().collect();
    let removed: Vec<&str> = pinned.difference(&current).copied().collect();
    assert!(
        added.is_empty() && removed.is_empty(),
        "jaq-core's native function set changed: added {added:?}, removed {removed:?}. \
         jaq-core's natives are not filtered by an allow-list, so review each added one \
         for I/O, environment, clock, time-zone or process access before accepting it \
         here; if one is unsafe, filter it out in src/jq/engine.rs."
    );
}

/// The sorted names of `jaq_core::funs()` in jaq-core 3.1.2, reviewed.
const CORE_NATIVES: &[&str] = &[
    "error_empty",
    "first",
    "key_values",
    "keys_unsorted",
    "last",
    "limit",
    "path",
    "path_value",
    "range",
    "skip",
];

#[test]
fn length_and_json_conversions_work() {
    let cases: [(&str, Value, Value); 7] = [
        ("length", json!([1, 2]), json!(2)),
        ("fromjson", json!("[1]"), json!([1])),
        ("tojson", json!([1]), json!("[1]")),
        ("indices(\",\")", json!("a,b"), json!([1])),
        ("tonumber", json!("3"), json!(3)),
        (
            "transpose",
            json!([[1, 2], [3, 4]]),
            json!([[1, 3], [2, 4]]),
        ),
        ("@json", json!([1, "a"]), json!("[1,\"a\"]")),
    ];
    for (filter, input, expected) in cases {
        let engine = JqEngine::compile(filter)
            .unwrap_or_else(|e| panic!("`{filter}` must compile with the jaq-json set: {e}"));
        assert_eq!(run(&engine, input).unwrap(), vec![expected], "{filter}");
    }
}

#[test]
fn jaq_json_natives_are_pinned() {
    let current: BTreeSet<&str> = jaq_json::funs::<jaq_core::data::JustLut<jaq_json::Val>>()
        .map(|f| f.0)
        .collect();
    let pinned: BTreeSet<&str> = JSON_NATIVES.iter().copied().collect();
    let added: Vec<&str> = current.difference(&pinned).copied().collect();
    let removed: Vec<&str> = pinned.difference(&current).copied().collect();
    assert!(
        added.is_empty() && removed.is_empty(),
        "jaq-json's native function set changed: added {added:?}, removed {removed:?}. \
         jaq-json's natives are not filtered by an allow-list, so review each added one \
         for I/O, environment, clock, time-zone or process access before accepting it \
         here; if one is unsafe, filter it out in src/jq/engine.rs."
    );
    // Every pinned native is callable through the engine's function set.
    let names = function_names();
    for name in JSON_NATIVES {
        assert!(
            names.iter().any(|n| n == name),
            "{name} is missing from function_names()"
        );
    }
}

/// The sorted names of `jaq_json::funs()` in jaq-json 2.0.3, reviewed: pure
/// value functions (`jaq-json-2.0.3 src/funs.rs:149-189`), no I/O, environment,
/// clock or process access.
const JSON_NATIVES: &[&str] = &[
    "bsearch", "contains", "fromjson", "has", "indices", "length", "tobytes", "tojson",
];
