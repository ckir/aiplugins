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
/// `Code::BadArgument` for a blank query, for a query Tantivy cannot parse (the
/// message repeats the query and explains the `:` and quoting rules) and for an
/// unknown field. `Code::Internal` if the throwaway index cannot be built.
pub fn parse_file_query(language: &LanguageRef, text: &str) -> Result<Box<dyn Query>> {
    if text.trim().is_empty() {
        return Err(PoreError::new(
            Code::BadArgument,
            "the query is empty; give a term, a \"phrase\", field:value or field:/regex/",
        ));
    }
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
                 \"std::io::Error\". The valid fields are `contents` and `filepath`; \
                 `filepath` is stored whole, so a regex on it matches the entire path."
            ),
        )
    })
}
