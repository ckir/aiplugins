// Copyright 2026 Costas Kirgoussios
// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
//
// Source-available software. It is NOT open source.
// Licensed under the PolyForm Noncommercial License 1.0.0 (LICENSE) together
// with the additional terms in LICENSE-ADDENDUM (evaluation grant,
// anti-circumvention). See both files at the repository root.

//! Splits a POSIX shell line into the segments that may be rewritten alone.
//!
//! This is deliberately not a shell parser. It reads left to right and stops at
//! the first thing it does not fully understand; everything from there on is
//! left out of the result, and so runs exactly as written. Whatever it does
//! return depends only on text already read, so giving up late never
//! invalidates an earlier segment.

use std::ops::Range;

/// Words that open a compound command, plus `exec`.
///
/// A segment inside a compound command may have its output redirected or piped
/// by something after the closing word (`for …; done > list.txt`), where rtk's
/// condensed output would end up as data. `exec > log` does the same to every
/// later segment. Matching these as arguments too (`echo wait for it`) only
/// costs a rewrite.
const STOP_WORDS: &[&str] = &[
    "if", "for", "while", "until", "select", "case", "function", "coproc", "{", "[[", "exec",
];

/// Byte ranges of the segments of `line` that are safe to consider separately.
///
/// Segments are separated by `;`, `&&`, `||` and newlines. A pipeline stays one
/// segment. Segments containing a substitution or a comment are omitted.
pub fn independent_segments(line: &str) -> Vec<Range<usize>> {
    let b = line.as_bytes();
    let mut found = Vec::new();
    let mut start = 0;
    let mut plain = true;
    let mut i = 0;

    while i < b.len() {
        if at_word_start(b, i) {
            if b[i] == b'#' {
                plain = false;
                while i < b.len() && b[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            if STOP_WORDS.contains(&word_at(line, i)) {
                return found;
            }
        }

        let next = b.get(i + 1).copied();
        let separator = match (b[i], next) {
            (b';', Some(b';')) | (b'<', Some(b'<')) | (b'(' | b')', _) => return found,
            (b'&', Some(b'&')) | (b'|', Some(b'|')) => 2,
            (b';', _) => 1,
            // After a pipe, a newline continues the pipeline.
            (b'\n', _) if !line[start..i].trim_end().ends_with(['|', '&']) => 1,
            (b'>', Some(b'|')) => {
                i += 2;
                continue;
            }
            _ => 0,
        };
        if separator > 0 {
            push(&mut found, line, start..i, plain);
            i += separator;
            start = i;
            plain = true;
            continue;
        }

        let Some(end) = skip_token(line, i) else {
            return found;
        };
        // Only single quotes make these literal; double quotes do not.
        if b[i] != b'\'' && (b[i..end].contains(&b'`') || b[i..end].windows(2).any(|w| w == b"$("))
        {
            plain = false;
        }
        i = end;
    }
    push(&mut found, line, start..b.len(), plain);
    found
}

fn push(found: &mut Vec<Range<usize>>, line: &str, range: Range<usize>, plain: bool) {
    let text = &line[range.clone()];
    let trimmed = text.trim();
    if plain && !trimmed.is_empty() {
        let start = range.start + (text.len() - text.trim_start().len());
        found.push(start..start + trimmed.len());
    }
}

/// Whether a new word begins at `i`.
fn at_word_start(b: &[u8], i: usize) -> bool {
    i == 0 || b[i - 1].is_ascii_whitespace() || b";|&()".contains(&b[i - 1])
}

/// The unquoted word beginning at `i`.
fn word_at(line: &str, i: usize) -> &str {
    let rest = &line.as_bytes()[i..];
    let len = rest
        .iter()
        .position(|c| c.is_ascii_whitespace() || b";|&()<>".contains(c))
        .unwrap_or(rest.len());
    // Both ends sit next to ASCII bytes, but `i` may be inside a character
    // when the previous one ended in a byte that only looks like whitespace.
    line.get(i..i + len).unwrap_or("")
}

/// Step over the character, quoted string or expansion at `i`, returning the
/// index after it, or `None` if it is unterminated or not understood.
fn skip_token(line: &str, i: usize) -> Option<usize> {
    let b = line.as_bytes();
    match (b[i], b.get(i + 1)) {
        (b'\\', _) => Some((i + 2).min(b.len())),
        (b'\'', _) => find(b, i + 1, b'\'').map(|end| end + 1),
        (b'"', _) => skip_double_quotes(line, i + 1),
        // `$'…'` has its own escaping rules.
        (b'$', Some(b'\'')) => None,
        _ => skip_expansion(line, i),
    }
}

/// The part of [`skip_token`] that also applies inside double quotes.
fn skip_expansion(line: &str, i: usize) -> Option<usize> {
    let b = line.as_bytes();
    match (b[i], b.get(i + 1)) {
        (b'\\', _) => Some((i + 2).min(b.len())),
        (b'`', _) => {
            let mut end = i + 1;
            while *b.get(end)? != b'`' {
                end += if b[end] == b'\\' { 2 } else { 1 };
            }
            (!line[i..end].contains("<<")).then_some(end + 1)
        }
        (b'$', Some(b'(')) => skip_substitution(line, i + 2),
        (b'$', Some(b'{')) => {
            let end = find(b, i + 2, b'}')?;
            // Quotes or nesting inside `${…}` could hide the real `}`.
            let nested = b[i + 2..end].iter().any(|c| b"'\"`{(\\".contains(c));
            (!nested).then_some(end + 1)
        }
        _ => Some(i + 1),
    }
}

fn skip_double_quotes(line: &str, mut i: usize) -> Option<usize> {
    while *line.as_bytes().get(i)? != b'"' {
        i = skip_expansion(line, i)?;
    }
    Some(i + 1)
}

/// Step to just past the `)` closing a `$(` whose contents begin at `i`.
fn skip_substitution(line: &str, mut i: usize) -> Option<usize> {
    let b = line.as_bytes();
    let mut depth = 1;
    loop {
        // Heredocs, comments and `case` patterns can all hold a `)` or a quote
        // that does not mean what it looks like.
        if at_word_start(b, i) && (*b.get(i)? == b'#' || word_at(line, i) == "case") {
            return None;
        }
        match *b.get(i)? {
            b'<' if b.get(i + 1) == Some(&b'<') => return None,
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i + 1);
                }
            }
            _ => {
                i = skip_token(line, i)?;
                continue;
            }
        }
        i += 1;
    }
}

fn find(b: &[u8], from: usize, needle: u8) -> Option<usize> {
    b.get(from..)?
        .iter()
        .position(|c| *c == needle)
        .map(|offset| from + offset)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn split(line: &str) -> Vec<&str> {
        independent_segments(line)
            .into_iter()
            .map(|range| &line[range])
            .collect()
    }

    #[test]
    fn splits_on_every_separator_but_keeps_pipelines_whole() {
        assert_eq!(
            split("a 1; b && c || d\ne | f |\n g 2>&1 &> x >| y"),
            ["a 1", "b", "c", "d", "e | f |\n g 2>&1 &> x >| y"]
        );
    }

    #[test]
    fn omits_only_the_segment_with_a_substitution() {
        assert_eq!(split(r#"a; echo "h=$(b; c ")" (d))"; e"#), ["a", "e"]);
        assert_eq!(split("a; echo `b; c`; e"), ["a", "e"]);
        assert_eq!(split("a; x=$(b $((1+2))); e"), ["a", "e"]);
    }

    #[test]
    fn separators_inside_quotes_and_escapes_do_not_split() {
        assert_eq!(
            split(r#"a ';' "; \" ;" \; ${x;y}; b"#),
            [r#"a ';' "; \" ;" \; ${x;y}"#, "b"]
        );
        assert_eq!(split("git rev-parse main@{upstream}; b").len(), 2);
    }

    #[test]
    fn a_comment_cannot_open_a_quote() {
        assert_eq!(split("a\n# it's; fine\nb"), ["a", "b"]);
        assert_eq!(split("a#b; c"), ["a#b", "c"]);
    }

    #[test]
    fn everything_from_an_unsupported_construct_on_is_left_alone() {
        for rest in [
            "cat <<EOF\nb; c\nEOF\nd",
            "(b; c); d",
            "f() { b; }; d",
            "{ b; c; } > out",
            "for x in 1; do\nb\ndone > out",
            "echo 1 | while read x; do b; done",
            "if b; then c; fi | d",
            "case x in x) b;; esac; d",
            "exec > log; d",
            "[[ b && c ]]; d",
            "echo $'it\\'s'; d",
            "echo 'unterminated; d",
            "echo \"unterminated; d",
            "echo $(unterminated; d",
            "echo $(cat <<EOF\n)\nEOF\n); d",
            "echo $(case x in x) b;; esac); d",
            "echo $(b # )\n); d",
            "echo ${x:-\"}\"}; d",
        ] {
            assert_eq!(split(&format!("a; {rest}")), ["a"], "rest: {rest}");
        }
    }

    #[test]
    fn arbitrary_text_never_panics() {
        // Every string of up to five of these pieces, at every byte offset the
        // scanner can reach, including truncated and multi-byte input.
        let pieces = [
            "a", "é", "\u{a0}", " ", "\n", ";", "&", "|", "\\", "'", "\"", "`", "$", "(", ")", "{",
            "}", "<", "#",
        ];
        let mut lines = vec![String::new()];
        for _ in 0..4 {
            lines = lines
                .iter()
                .flat_map(|l| pieces.iter().map(move |p| format!("{l}{p}")))
                .collect();
            for line in &lines {
                split(line);
            }
        }
    }
}
