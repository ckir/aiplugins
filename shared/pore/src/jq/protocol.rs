// Copyright 2026 Costas Kirgoussios
// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
//
// Source-available software. It is NOT open source.
// Licensed under the PolyForm Noncommercial License 1.0.0 (LICENSE) together
// with the additional terms in LICENSE-ADDENDUM (evaluation grant,
// anti-circumvention). See both files at the repository root.

//! The wire between the parent and the jq worker (spec 6.7).
//!
//! The request is one JSON object `{"filter": <string>, "input": <json>}` on
//! the worker's stdin, followed by end of input. Every stdout line is one of
//! `{"o": <value>}` (an output), `{"s": "done"}` or
//! `{"s": "error", "kind": "compile"|"runtime"|"halt", "message": <string>}`.
//! An output is always wrapped, so a filter output can never be mistaken for a
//! status line.

use serde_json::{json, Value};

/// The kinds of an error status line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ErrorKind {
    Compile,
    Runtime,
    Halt,
}

impl ErrorKind {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            ErrorKind::Compile => "compile",
            ErrorKind::Runtime => "runtime",
            ErrorKind::Halt => "halt",
        }
    }

    fn parse(s: &str) -> Option<ErrorKind> {
        match s {
            "compile" => Some(ErrorKind::Compile),
            "runtime" => Some(ErrorKind::Runtime),
            "halt" => Some(ErrorKind::Halt),
            _ => None,
        }
    }
}

/// One decoded stdout line.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Line {
    Output(Value),
    Done,
    Error { kind: ErrorKind, message: String },
}

/// The request bytes. `input_json` must already be valid JSON text.
pub(crate) fn encode_request(filter: &str, input_json: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(input_json.len() + filter.len() + 32);
    out.extend_from_slice(b"{\"filter\":");
    out.extend_from_slice(Value::String(filter.to_string()).to_string().as_bytes());
    out.extend_from_slice(b",\"input\":");
    out.extend_from_slice(input_json);
    out.push(b'}');
    out
}

/// Parse a request into its filter and input.
pub(crate) fn decode_request(bytes: &[u8]) -> Result<(String, Value), String> {
    let mut value: Value = serde_json::from_slice(bytes).map_err(|e| e.to_string())?;
    let object = value
        .as_object_mut()
        .ok_or("the request is not an object")?;
    if object.len() != 2 {
        return Err("the request must have exactly `filter` and `input`".to_string());
    }
    let filter = match object.remove("filter") {
        Some(Value::String(s)) => s,
        _ => return Err("`filter` is missing or not a string".to_string()),
    };
    let input = object.remove("input").ok_or("`input` is missing")?;
    Ok((filter, input))
}

/// The line (without its newline) for one output.
pub(crate) fn encode_output(value: &Value) -> String {
    json!({ "o": value }).to_string()
}

/// The line (without its newline) for the end of a successful stream.
pub(crate) fn encode_done() -> String {
    json!({ "s": "done" }).to_string()
}

/// The line (without its newline) for a failed stream.
pub(crate) fn encode_error(kind: ErrorKind, message: &str) -> String {
    json!({ "s": "error", "kind": kind.as_str(), "message": message }).to_string()
}

/// Decode one stdout line (without its newline).
pub(crate) fn decode_line(line: &[u8]) -> Result<Line, String> {
    let mut value: Value = serde_json::from_slice(line).map_err(|e| e.to_string())?;
    let object = value.as_object_mut().ok_or("the line is not an object")?;
    if object.len() == 1 {
        if let Some(output) = object.remove("o") {
            return Ok(Line::Output(output));
        }
        if let Some(Value::String(s)) = object.get("s") {
            if s == "done" {
                return Ok(Line::Done);
            }
        }
    } else if object.len() == 3 && object.get("s") == Some(&Value::String("error".into())) {
        let kind = object
            .get("kind")
            .and_then(Value::as_str)
            .and_then(ErrorKind::parse)
            .ok_or("an error line has an unknown `kind`")?;
        let message = object
            .get("message")
            .and_then(Value::as_str)
            .ok_or("an error line has no `message`")?
            .to_string();
        return Ok(Line::Error { kind, message });
    }
    Err("the line is neither an output nor a status".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_round_trips_and_status_lookalikes_stay_outputs() {
        for v in [
            json!(1),
            json!({"s": "done"}),
            json!({"s": "error", "kind": "halt", "message": "x"}),
            json!({"o": 1}),
        ] {
            assert_eq!(
                decode_line(encode_output(&v).as_bytes()),
                Ok(Line::Output(v.clone()))
            );
        }
    }

    #[test]
    fn status_lines_round_trip() {
        assert_eq!(decode_line(encode_done().as_bytes()), Ok(Line::Done));
        for kind in [ErrorKind::Compile, ErrorKind::Runtime, ErrorKind::Halt] {
            assert_eq!(
                decode_line(encode_error(kind, "m \"q\"").as_bytes()),
                Ok(Line::Error {
                    kind,
                    message: "m \"q\"".to_string()
                })
            );
        }
    }

    #[test]
    fn malformed_lines_are_rejected() {
        for bad in [
            "",
            "1",
            "[]",
            "{}",
            r#"{"x":1}"#,
            r#"{"o":1,"s":"done"}"#,
            r#"{"s":"other"}"#,
            r#"{"s":"error","kind":"weird","message":"m"}"#,
            r#"{"s":"error","kind":"halt"}"#,
            r#"{"o":1"#,
        ] {
            assert!(decode_line(bad.as_bytes()).is_err(), "{bad}");
        }
    }

    #[test]
    fn request_round_trips() {
        let bytes = encode_request("a \"b\" | .", br#"{"k":[1,2]}"#);
        assert_eq!(
            decode_request(&bytes),
            Ok(("a \"b\" | .".to_string(), json!({"k": [1, 2]})))
        );
        assert!(decode_request(b"{}").is_err());
        assert!(decode_request(br#"{"filter":1,"input":2}"#).is_err());
    }
}
