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

/// The cap counts every `(`, whatever surrounds it. Tantivy reads `\"`, `'"'` and
/// `field:/"/` without opening a phrase and a `)` inside a quote or a regex is not
/// a closer for it, so a lexer that tracks quotes or depth can be made to hide
/// nesting (capstone r1 M1: 17 levels behind `\"` parsed for 2 s; r2 A1: groups
/// of 7 `(` each followed by a quoted run of `)` reset a depth counter).
#[test]
fn every_open_paren_counts_wherever_quotes_and_closers_are() {
    let reset = format!("{}x \")))))))\" ", "(".repeat(7)).repeat(4);
    let mut hostile = vec![reset];
    for prefix in ["\\\" ", "'\"' ", "contents:/\"/ ", "\"x\" \""] {
        hostile.push(format!("{prefix}{}", nested(17)));
    }
    for text in hostile {
        let started = std::time::Instant::now();
        let err = bad(&text);
        assert_eq!(err.code, Code::BadArgument, "{text}");
        assert!(
            started.elapsed() < std::time::Duration::from_secs(1),
            "{text}"
        );
    }
    let quoted = format!("\"{}\"", "(".repeat(20));
    assert_eq!(bad(&quoted).code, Code::BadArgument);
    let shallow = format!("\"{}\"", "(".repeat(8));
    assert!(parse_file_query(&LanguageRef::English, &shallow).is_ok());
}

/// Only `(` recurses in Tantivy's grammar, so `[` and `{` are not counted: a
/// code regex with many character classes and repeat counts is a normal query.
#[test]
fn square_and_curly_brackets_are_not_counted() {
    let regex = "contents:/[a-z]{1,4}_[a-z]{1,4}_[a-z]{1,4}_[a-z]{1,4}_[a-z]{1,4}/";
    assert!(parse_file_query(&LanguageRef::English, regex).is_ok());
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

/// Capstone r5 (owner ruling V1): at most `MAX_QUERY_REGEXES` regexes, counted by
/// Tantivy's own grammar, so a boosted group is seen and a slash in a phrase is not
/// a regex.
#[test]
fn at_most_four_regexes_are_accepted() {
    let four = "ext:/a/ ext:/b/ contents:/c.*/ filepath:/d/";
    assert!(parse_file_query(&LanguageRef::English, four).is_ok());
    let five = format!("{four} ext:/e/");
    let err = bad(&five);
    assert_eq!(err.code, Code::BadArgument);
    assert!(err.message.contains("regular expressions"), "{err}");
    assert!(
        !err.message.contains("ext:/e/"),
        "the query is not echoed: {err}"
    );
}

#[test]
fn regexes_inside_a_boosted_group_are_counted() {
    let err = bad("(ext:/a/ ext:/b/ ext:/c/)^2 ext:/d/ ext:/e/");
    assert!(err.message.contains("regular expressions"), "{err}");
}

#[test]
fn slashes_in_phrases_and_terms_are_not_regexes() {
    for text in [
        "\"src/a/b/c/d/e/f/g/h\"",
        "\"a/b\" \"c/d\" \"e/f\" \"g/h\" \"i/j\" \"k/l\"",
    ] {
        assert!(
            parse_file_query(&LanguageRef::English, text).is_ok(),
            "{text:?}"
        );
    }
}

/// The reason for the cap: regexes that do not compile cost about 0.45 s each in
/// a release build and Tantivy compiles all of them. A query of that kind is
/// refused before any is compiled.
#[test]
fn many_uncompilable_regexes_are_refused_before_they_are_compiled() {
    let text: Vec<String> = (0..150)
        .map(|i| format!("ext:/a{{0,{}}}a{{{}}}/", 900 + i, 900 + i))
        .collect();
    let text = text.join(" ");
    assert!(text.len() <= 4096, "{}", text.len());
    let start = std::time::Instant::now();
    let err = bad(&text);
    assert!(err.message.contains("regular expressions"), "{err}");
    assert!(
        start.elapsed() < std::time::Duration::from_secs(1),
        "took {:?}",
        start.elapsed()
    );
}
