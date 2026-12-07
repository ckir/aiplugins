// Copyright 2026 Costas Kirgoussios
// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
//
// Source-available software. It is NOT open source.
// Licensed under the PolyForm Noncommercial License 1.0.0 (LICENSE) together
// with the additional terms in LICENSE-ADDENDUM (evaluation grant,
// anti-circumvention). See both files at the repository root.

mod common;
use common::*;

use pore::file::{FileIndexOptions, FileSearchOptions};
use pore::language::LanguageRef;
use pore::query::parse_file_query;
use pore::Code;

fn bad(text: &str) -> pore::PoreError {
    match parse_file_query(&LanguageRef::English, text) {
        Ok(_) => panic!("{text:?} should not parse"),
        Err(e) => e,
    }
}

#[test]
fn blank_query_is_bad_argument() {
    for text in ["", "   "] {
        let err = bad(text);
        assert_eq!(err.code, Code::BadArgument, "{text:?}");
    }
}

#[test]
fn colon_query_is_bad_argument_with_the_hint() {
    let err = bad("std::io::Error");
    assert_eq!(err.code, Code::BadArgument);
    for needle in [
        "std::io::Error",
        ":",
        "field name",
        "quoted",
        "contents",
        "filepath",
    ] {
        assert!(
            err.message.contains(needle),
            "message lacks {needle:?}: {}",
            err.message
        );
    }
}

#[test]
fn quoted_phrase_with_colons_parses() {
    assert!(parse_file_query(&LanguageRef::English, "\"std::io::Error\"").is_ok());
}

#[test]
fn field_syntax_parses() {
    for text in ["filepath:foo", "contents:bar"] {
        assert!(
            parse_file_query(&LanguageRef::English, text).is_ok(),
            "{text:?}"
        );
    }
}

#[test]
fn regex_syntax_parses() {
    assert!(parse_file_query(&LanguageRef::English, "contents:/pore.*/").is_ok());
}

#[test]
fn unknown_field_is_bad_argument() {
    let err = bad("nosuchfield:foo");
    assert_eq!(err.code, Code::BadArgument);
}

#[test]
fn parse_needs_no_directory_and_the_query_runs_on_a_real_index() {
    let query = parse_file_query(&LanguageRef::English, "pore").unwrap();
    let opts = FileIndexOptions::default();
    let (_tmp_a, index_a) =
        create_test_file_index(&[("a.txt", "pore here"), ("b.txt", "nothing")], &opts);
    let (_tmp_b, index_b) = create_test_file_index(
        &[("c.txt", "pore pore"), ("d.txt", "pore"), ("e.txt", "no")],
        &opts,
    );
    let hits_a = index_a
        .search(&*query, &FileSearchOptions::default())
        .unwrap()
        .hits;
    let hits_b = index_b
        .search(&*query, &FileSearchOptions::default())
        .unwrap()
        .hits;
    assert_eq!(hits_a.len(), 1);
    assert!(hits_a[0].path.to_string_lossy().ends_with("a.txt"));
    assert_eq!(hits_b.len(), 2);
}

fn nested(depth: usize) -> String {
    format!("{}a{}", "(".repeat(depth), ")".repeat(depth))
}

#[test]
fn deeply_nested_parentheses_are_refused_quickly() {
    let started = std::time::Instant::now();
    let err = bad(&nested(64));
    assert_eq!(err.code, Code::BadArgument);
    assert!(started.elapsed() < std::time::Duration::from_secs(1));
    assert!(parse_file_query(&LanguageRef::English, &nested(8)).is_ok());
    assert_eq!(bad(&nested(9)).code, Code::BadArgument);
}

#[test]
fn overlong_query_is_refused_without_echo() {
    let err = bad(&"a".repeat(4097));
    assert_eq!(err.code, Code::BadArgument);
    assert!(
        !err.message.contains(&"a".repeat(100)),
        "the message echoes the query"
    );
    assert!(parse_file_query(&LanguageRef::English, &"a".repeat(4096)).is_ok());
}

/// Quotes are not tracked: Tantivy reads `\"`, `'"'` and `field:/"/` without
/// opening a phrase, so brackets after them still nest (capstone r1, M1: 17
/// levels behind `\"` parsed for 2 s). Every bracket counts, quoted or not.
#[test]
fn brackets_count_wherever_a_quote_appears() {
    for prefix in ["\\\" ", "'\"' ", "contents:/\"/ ", "\"x\" \""] {
        let started = std::time::Instant::now();
        let err = bad(&format!("{prefix}{}", nested(17)));
        assert_eq!(err.code, Code::BadArgument, "{prefix}");
        assert!(
            started.elapsed() < std::time::Duration::from_secs(1),
            "{prefix}"
        );
    }
    let text = format!("\"{}\"", "(".repeat(20));
    assert_eq!(bad(&text).code, Code::BadArgument);
    let shallow = format!("\"{}\"", "(".repeat(8));
    assert!(parse_file_query(&LanguageRef::English, &shallow).is_ok());
}

#[test]
fn stray_closers_do_not_underflow() {
    let result = parse_file_query(&LanguageRef::English, ")))((a");
    if let Err(e) = result {
        assert_eq!(e.code, Code::BadArgument);
    }
}

#[test]
fn parsed_query_stems_like_the_index() {
    let query = parse_file_query(&LanguageRef::English, "running").unwrap();
    let (_tmp, index) = create_test_file_index(
        &[("a.txt", "the build runs fast"), ("b.txt", "nothing")],
        &FileIndexOptions::default(),
    );
    let hits = index
        .search(&*query, &FileSearchOptions::default())
        .unwrap()
        .hits;
    assert_eq!(hits.len(), 1);
    assert!(hits[0].path.to_string_lossy().ends_with("a.txt"));
}
