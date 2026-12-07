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
/// [`MAX_QUERY_BYTES`] or with more than [`MAX_QUERY_PARENS`] `(`, for a query Tantivy cannot parse (the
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
                 `filepath` is stored whole, so a regex on it matches the entire path."
            ),
        )
    })
}
