// Copyright 2026 Costas Kirgoussios
// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
//
// Source-available software. It is NOT open source.
// Licensed under the PolyForm Noncommercial License 1.0.0 (LICENSE) together
// with the additional terms in LICENSE-ADDENDUM (evaluation grant,
// anti-circumvention). See both files at the repository root.

//! Parsing of file-search queries.

use std::path::Path;

use tantivy::query::{Query, QueryParser};
use tantivy::query_grammar::{parse_query as parse_grammar, UserInputAst, UserInputLeaf};

use crate::common::{create_index, OpenMode};
use crate::error::{Code, PoreError, Result};
use crate::file::{FileIndexOptions, FileMetadata};
use crate::language::LanguageRef;

/// The longest query accepted, in bytes.
pub const MAX_QUERY_BYTES: usize = 4096;

/// The most `(` characters accepted anywhere in a query. Tantivy's parser takes
/// exponential time on nested parentheses (depth 14 took 0.5 s and depth 18 took
/// 8 s in a debug build), so the count is bounded before it runs. Only `(`
/// recurses in its grammar: `[` and `{` delimit flat ranges and sets, which a
/// 18-deep probe parsed in microseconds.
pub const MAX_QUERY_PARENS: usize = 8;

/// The most regular expressions (`field:/re/`) accepted in a query. Tantivy compiles
/// every regex of a query on the calling thread before any deadline applies, and
/// keeps going after one fails: a regex that does not compile costs about 0.45 s
/// and a query of 4096 bytes holds about 195 of them (10 took 4.5 s in a release
/// build; the same query of 190 regexes that do compile peaked at about 810 MiB).
/// Tantivy has no size limit to set (`tantivy-fst` fixes it at 10 MiB and 1000
/// states), so the count is bounded instead: 4 regexes cost at most about 4 s and
/// 25 MiB.
pub const MAX_QUERY_REGEXES: usize = 4;

/// The number of regex leaves in `ast`, whatever clause or boost they sit in.
fn count_regexes(ast: &UserInputAst) -> usize {
    match ast {
        UserInputAst::Clause(clauses) => clauses.iter().map(|(_, c)| count_regexes(c)).sum(),
        UserInputAst::Boost(inner, _) => count_regexes(inner),
        UserInputAst::Leaf(leaf) => usize::from(matches!(**leaf, UserInputLeaf::Regex { .. })),
    }
}

/// Rejects a query that holds more than [`MAX_QUERY_REGEXES`] regexes, before
/// Tantivy compiles any. The grammar is Tantivy's own, so the count cannot
/// disagree with what the query parser compiles, and it sees inside boosted
/// groups. A query the grammar cannot parse passes here: the query parser reports
/// it with the hint.
fn check_regexes(text: &str) -> Result<()> {
    let Ok(ast) = parse_grammar(text) else {
        return Ok(());
    };
    if count_regexes(&ast) > MAX_QUERY_REGEXES {
        return Err(PoreError::new(
            Code::BadArgument,
            format!(
                "query has more than {MAX_QUERY_REGEXES} regular expressions; combine them \
                 with `|` in one regex or split the search"
            ),
        ));
    }
    Ok(())
}

/// Rejects a query that is too long or has too many `(`, without echoing the
/// query.
///
/// The count covers the whole text and ignores quotes and closers on purpose.
/// Tantivy also reads `\"`, `'"'` and `field:/"/` without opening a phrase, and
/// a `)` inside a quote or a regex is not a closer for it, so any lexer that
/// tracks quotes or depth can be made to disagree with Tantivy and hide nesting
/// (measured: 17 levels behind `\"` parsed for 2 s, and groups of 7 `(` each
/// followed by a quoted run of `)` reset a depth counter while Tantivy's groups
/// stayed open). Any nesting depth Tantivy reaches needs that many `(`, so the
/// count is an upper bound on it whatever the lexing, and it can only over-count.
fn check_limits(text: &str) -> Result<()> {
    if text.len() > MAX_QUERY_BYTES {
        return Err(PoreError::new(
            Code::BadArgument,
            format!("query is longer than {MAX_QUERY_BYTES} bytes"),
        ));
    }
    if text.chars().filter(|&c| c == '(').count() > MAX_QUERY_PARENS {
        return Err(PoreError::new(
            Code::BadArgument,
            format!("query has more than {MAX_QUERY_PARENS} `(` characters"),
        ));
    }
    Ok(())
}

/// Parses `text` as a file-search query over the `contents` field, with regex
/// queries (`field:/re/`) enabled.
///
/// The query is parsed against a throwaway in-RAM index that has the file schema
/// and the tokenizer of `language`. Field ids are the same in every index of this
/// schema, so the returned query can be run against any real file index of the
/// same language. No root, directory or cache is needed, so a bad query is
/// rejected before any indexing starts.
///
/// # Errors
/// `Code::BadArgument` for a blank query, for one longer than
/// [`MAX_QUERY_BYTES`], with more than [`MAX_QUERY_PARENS`] `(` or with more than
/// [`MAX_QUERY_REGEXES`] regexes, for a query Tantivy cannot parse (the
/// message repeats the query and explains the `:` and quoting rules) and for an
/// unknown field. `Code::Internal` if the throwaway index cannot be built.
pub fn parse_file_query(language: &LanguageRef, text: &str) -> Result<Box<dyn Query>> {
    if text.trim().is_empty() {
        return Err(PoreError::new(
            Code::BadArgument,
            "the query is empty; give a term, a \"phrase\", field:value or field:/regex/",
        ));
    }
    check_limits(text)?;
    check_regexes(text)?;
    let options = FileIndexOptions {
        language: *language,
        glob: Vec::new(),
    };
    let (_, index) = create_index::<FileMetadata, _, _, _, _>(
        None::<&Path>,
        &options,
        "filepath",
        vec!["contents".to_string()],
        true,
        OpenMode::ExistingOnly,
    )?;
    let contents = index
        .schema()
        .get_field("contents")
        .map_err(|e| PoreError::new(Code::Internal, e.to_string()))?;
    let mut parser = QueryParser::for_index(&index, vec![contents]);
    parser.allow_regexes();
    parser.parse_query(text).map_err(|e| {
        PoreError::new(
            Code::BadArgument,
            format!(
                "cannot parse the query {text:?}: {e}. A `:` introduces a field name \
                 (`field:value`), so a phrase that contains `:` must be quoted, for example \
                 \"std::io::Error\". The valid fields are `contents`, `filepath` and `ext`; \
                 `filepath` is stored whole, so a regex on it matches the entire path \
                 (relative to the root, also under a `dir`)."
            ),
        )
    })
}
