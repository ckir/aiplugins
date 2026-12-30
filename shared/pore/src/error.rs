// Copyright 2026 Costas Kirgoussios
// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
//
// Source-available software. It is NOT open source.
// Licensed under the PolyForm Noncommercial License 1.0.0 (LICENSE) together
// with the additional terms in LICENSE-ADDENDUM (evaluation grant,
// anti-circumvention). See both files at the repository root.

//! Error codes and the engine error type.

use std::fmt;

use serde::Serialize;

/// The stable error codes of the engine; the snake_case names are the contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Code {
    OutsideRoots,
    NoWorkspace,
    Busy,
    TooLarge,
    Timeout,
    BadArgument,
    NotFound,
    IndexIncompatible,
    JqFailed,
    Internal,
}

impl Code {
    /// The snake_case name of the code.
    pub fn as_str(self) -> &'static str {
        match self {
            Code::OutsideRoots => "outside_roots",
            Code::NoWorkspace => "no_workspace",
            Code::Busy => "busy",
            Code::TooLarge => "too_large",
            Code::Timeout => "timeout",
            Code::BadArgument => "bad_argument",
            Code::NotFound => "not_found",
            Code::IndexIncompatible => "index_incompatible",
            Code::JqFailed => "jq_failed",
            Code::Internal => "internal",
        }
    }
}

/// An engine error: a stable code plus a human-readable message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PoreError {
    pub code: Code,
    pub message: String,
}

impl PoreError {
    pub fn new(code: Code, message: impl Into<String>) -> Self {
        PoreError {
            code,
            message: message.into(),
        }
    }
}

impl fmt::Display for PoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code.as_str(), self.message)
    }
}

impl std::error::Error for PoreError {}

impl From<std::io::Error> for PoreError {
    fn from(e: std::io::Error) -> Self {
        PoreError::new(Code::Internal, e.to_string())
    }
}

pub type Result<T> = std::result::Result<T, PoreError>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_strings_are_the_spec_names() {
        let all = [
            Code::OutsideRoots,
            Code::NoWorkspace,
            Code::Busy,
            Code::TooLarge,
            Code::Timeout,
            Code::BadArgument,
            Code::NotFound,
            Code::IndexIncompatible,
            Code::JqFailed,
            Code::Internal,
        ];
        let names: Vec<&str> = all.iter().map(|c| c.as_str()).collect();
        assert_eq!(
            names,
            [
                "outside_roots",
                "no_workspace",
                "busy",
                "too_large",
                "timeout",
                "bad_argument",
                "not_found",
                "index_incompatible",
                "jq_failed",
                "internal",
            ]
        );
    }

    #[test]
    fn error_text_starts_with_the_code() {
        assert_eq!(PoreError::new(Code::Busy, "x").to_string(), "busy: x");
    }

    #[test]
    fn io_error_maps_to_internal() {
        let e: PoreError = std::io::Error::other("boom").into();
        assert_eq!(e.code, Code::Internal);
        assert!(e.message.contains("boom"));
    }
}
