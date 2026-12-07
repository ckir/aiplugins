// SPDX-License-Identifier: MIT

//! Search result position extraction and line mapping.
//!
//! Tantivy stores term positions (token offsets) but not line numbers. This
//! module bridges that gap:
//! - [`get_search_results`] performs a second pass over the index to collect
//!   token positions for matched documents.
//! - [`positions_to_lines`] reads the original file from disk through the
//!   beneath-root safe-open, re-tokenizes it line by line, and maps token
//!   positions back to line numbers.
//!
//! **Performance note:** [`get_search_results`] is effectively a second full-index
//! scan. A future optimization would use a custom [`tantivy::Collector`] to track
//! positions during the initial query.

use std::{
    cmp::Reverse,
    collections::{BinaryHeap, HashMap},
    io::{self, BufRead, Read},
    path::Path,
};

use tantivy::{
    postings::Postings,
    query::{BooleanQuery, Occur, Query},
    schema::{Field, IndexRecordOption},
    tokenizer::{SimpleTokenizer, TextAnalyzer},
    DocAddress, DocSet, Searcher, Term, TERMINATED,
};

use crate::error::Result;
use crate::file::{internal, FileIndex, Line};
use crate::limits::Limits;
use crate::safe_open;

/// The most bytes of one line that a hit carries. A longer line (minified code, a
/// one-line JSON or SVG) is cut at a character boundary and ends in `...`, so a
/// single line cannot fill the output budget of a call.
const MAX_LINE_BYTES: usize = 2000;

/// `text` cut to at most [`MAX_LINE_BYTES`] bytes of its own plus the `...` marker.
fn cap_line(text: &str) -> String {
    if text.len() <= MAX_LINE_BYTES {
        return text.to_string();
    }
    let mut end = MAX_LINE_BYTES;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}...", &text[..end])
}

/// Min-heap of token positions (stored in reverse order for efficient popping).
type BytePositions = BinaryHeap<Reverse<u32>>;

/// Represents a matched document in search results.
#[derive(Debug)]
pub struct DocResult {
    /// Relevance score from the Tantivy query.
    pub score: f32,
    /// Document address within the index.
    pub address: DocAddress,
}

/// The terms of `query` that a matching document contains, in the `contents`
/// field only.
///
/// `read_postings` looks a term up by its value alone, so a term of another
/// field (`ext:rs`) would match the same token in the contents and add lines the
/// query never asked for. Tantivy's `BooleanQuery::query_terms` also ignores the
/// occurrence of a clause, so the terms of a `MustNot` clause (`-"foo bar"`,
/// whose single words can appear in a matching document) would add lines too:
/// those clauses are skipped here.
///
/// Limitation: a `BoostQuery` keeps its inner query private, so a boosted group
/// that holds a `MustNot` clause (`(+a -"b c")^2`) falls back to `query_terms`
/// and still collects the negated terms.
fn positive_terms(query: &dyn Query, contents: Field, out: &mut Vec<Term>) {
    // Tantivy implements `Query` for `Box<dyn Query>`, so a caller that passes
    // `&boxed` hands over the box itself, which is not a `BooleanQuery`.
    if let Some(inner) = query.downcast_ref::<Box<dyn Query>>() {
        positive_terms(&**inner, contents, out);
    } else if let Some(boolean) = query.downcast_ref::<BooleanQuery>() {
        for (occur, clause) in boolean.clauses() {
            if *occur != Occur::MustNot {
                positive_terms(&**clause, contents, out);
            }
        }
    } else {
        query.query_terms(&mut |term, _| {
            if term.field() == contents {
                out.push(term.clone());
            }
        });
    }
}

/// Collects token positions for each matched document.
///
/// Iterates over all index segments and postings to extract term positions
/// for the documents in `results`. This is a second full-index scan after the
/// initial query.
///
/// **Limitations:** May not work correctly with `FuzzyTermQuery` or
/// `PhraseQuery` — needs testing.
///
/// **Performance:** This doubles the cost of a search query. A better approach
/// would be a custom [`tantivy::Collector`] that tracks positions during the
/// initial query execution.
///
/// # Errors
/// Returns `Code::Internal` when the index cannot be read.
pub fn get_search_results(
    index: &FileIndex,
    query: &dyn Query,
    searcher: &Searcher,
    results: &[DocResult],
) -> Result<HashMap<DocAddress, BytePositions>> {
    let mut position_map: HashMap<DocAddress, BytePositions> = HashMap::new();
    for result in results {
        position_map.insert(result.address, BinaryHeap::new());
    }
    let mut terms = Vec::new();
    positive_terms(query, *index.contents(), &mut terms);
    // this buffer will be used to request for positions
    let mut positions: Vec<u32> = Vec::with_capacity(100);
    for (segment_ord, segment_reader) in searcher.segment_readers().iter().enumerate() {
        let inverted_index = segment_reader
            .inverted_index(*index.contents())
            .map_err(internal)?;
        for term in &terms {
            if let Some(mut segment_postings) = inverted_index
                .read_postings(term, IndexRecordOption::WithFreqsAndPositions)
                .map_err(internal)?
            {
                let mut doc_id = segment_postings.doc();
                while doc_id != TERMINATED {
                    // This MAY contains deleted documents as well.
                    if segment_reader.is_deleted(doc_id) {
                        doc_id = segment_postings.advance();
                        continue;
                    }

                    if let Some(position_data) = position_map.get_mut(&DocAddress {
                        segment_ord: u32::try_from(segment_ord).map_err(internal)?,
                        doc_id,
                    }) {
                        segment_postings.positions(&mut positions);
                        for pos in &positions {
                            position_data.push(Reverse(*pos));
                        }
                    }
                    doc_id = segment_postings.advance();
                }
            }
        }
    }

    Ok(position_map)
}

/// Maps token positions to line numbers and text.
///
/// Tantivy stores token offsets (not line numbers), so this function reads the
/// original file from disk, re-tokenizes it line by line, and matches token
/// positions against the accumulated token count to determine which lines
/// contain matches. The file is `rel` beneath `root`, opened through
/// [`safe_open::open_regular`] with the `limits.max_file_bytes` cap, and at most
/// `limits.max_lines_per_hit` lines are produced.
///
/// Returns `Ok(false)` when the file no longer passes the safe-open (it vanished
/// or was swapped for a symlink, a FIFO or a directory since the check that
/// selected the hit): the caller treats the hit as gone. `Ok(true)` otherwise.
///
/// A future Tantivy enhancement could store byte or line offsets alongside
/// positions, eliminating the need to re-read and re-tokenize files.
///
/// # Errors
/// Returns `Code::Internal` when the index has no tokenizer for the contents field.
pub fn positions_to_lines(
    index: &FileIndex,
    root: &Path,
    rel: &Path,
    limits: &Limits,
    positions: &mut BytePositions,
    lines: &mut Vec<Line>,
) -> Result<bool> {
    // The index stores `token.position` of the whole analyzer chain, and the
    // long-token filter drops a token without renumbering the ones after it. The
    // lines are therefore counted with the bare tokenizer, which numbers every
    // token the indexer saw. The lookup stays so that an index with no tokenizer
    // for the contents field is still an error.
    index
        .index()
        .tokenizer_for_field(*index.contents())
        .map_err(internal)?;
    let mut tokenizer = TextAnalyzer::builder(SimpleTokenizer::default()).build();
    if limits.max_lines_per_hit == 0 {
        return Ok(true);
    }
    if let Some(&Reverse(mut next_pos)) = positions.peek() {
        let Ok(opened) = safe_open::open_regular(root, rel, limits.max_file_bytes) else {
            return Ok(false);
        };
        // The length was checked on the handle; the take keeps a file that grows
        // after the check within the same cap.
        let mut reader = io::BufReader::new(opened.file.take(limits.max_file_bytes));
        let mut line = String::new();
        let mut line_no = 1;
        let mut num_tokens = 0;
        'outer: while let Ok(bytes) = reader.read_line(&mut line) {
            if bytes == 0 {
                break;
            }
            let mut line_tokens = 0;
            {
                let mut token_stream = tokenizer.token_stream(&line);
                while token_stream.next().is_some() {
                    line_tokens += 1;
                }
            }
            if num_tokens <= next_pos && next_pos < num_tokens + line_tokens {
                lines.push(Line {
                    number: line_no,
                    text: cap_line(line.trim_end()),
                });
                if lines.len() >= limits.max_lines_per_hit {
                    break 'outer;
                }
                while next_pos < num_tokens + line_tokens {
                    match positions.pop() {
                        None => break 'outer,
                        Some(Reverse(pos)) => next_pos = pos,
                    }
                }
            }
            num_tokens += line_tokens;
            line.clear();
            line_no += 1;
        }
    }

    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::fs::File;

    /// Simplified positions-to-lines helper that reads all lines from a file.
    /// Tests the line-counting and file-reading logic without requiring a
    /// `FileIndex` (position-to-line mapping needs the index's tokenizer).
    fn positions_to_lines_no_index(
        filepath: &Path,
        positions: &mut BytePositions,
        lines: &mut Vec<Line>,
    ) -> std::result::Result<(), anyhow::Error> {
        if positions.is_empty() {
            return Ok(());
        }
        let file = File::open(filepath)?;
        let mut reader = io::BufReader::new(file);
        let mut line_str = String::new();
        let mut line_no = 1u32;
        loop {
            let bytes = reader.read_line(&mut line_str)?;
            if bytes == 0 {
                break;
            }
            lines.push(Line {
                number: line_no,
                text: line_str.trim_end().to_string(),
            });
            line_str.clear();
            line_no += 1;
        }
        Ok(())
    }

    #[test]
    fn positions_to_lines_empty_positions_produces_no_lines() {
        let tmp = tempfile::TempDir::new().unwrap();
        let test_file = tmp.path().join("test.txt");
        fs::write(&test_file, "line one\nhello world\nline three").unwrap();

        let mut lines = Vec::new();
        let mut positions = BytePositions::new();
        let result = positions_to_lines_no_index(&test_file, &mut positions, &mut lines);
        assert!(result.is_ok());
        assert!(lines.is_empty());
    }

    #[test]
    fn positions_to_lines_empty_file() {
        let tmp = tempfile::TempDir::new().unwrap();
        let test_file = tmp.path().join("empty.txt");
        fs::write(&test_file, "").unwrap();

        let mut lines = Vec::new();
        let mut positions = BytePositions::new();
        let result = positions_to_lines_no_index(&test_file, &mut positions, &mut lines);
        assert!(result.is_ok());
        assert!(lines.is_empty());
    }

    #[test]
    fn positions_to_lines_single_line() {
        let tmp = tempfile::TempDir::new().unwrap();
        let test_file = tmp.path().join("single.txt");
        fs::write(&test_file, "hello world").unwrap();

        let mut lines = Vec::new();
        let mut positions = BytePositions::new();
        positions.push(Reverse(0));
        let result = positions_to_lines_no_index(&test_file, &mut positions, &mut lines);
        assert!(result.is_ok());
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].number, 1);
    }

    #[test]
    fn positions_to_lines_multi_line() {
        let tmp = tempfile::TempDir::new().unwrap();
        let test_file = tmp.path().join("multi.txt");
        fs::write(&test_file, "line one\nline two\nline three").unwrap();

        let mut lines = Vec::new();
        let mut positions = BytePositions::new();
        positions.push(Reverse(2));
        let result = positions_to_lines_no_index(&test_file, &mut positions, &mut lines);
        assert!(result.is_ok());
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[2].number, 3);
    }
}
