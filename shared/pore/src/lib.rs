// Copyright 2026 Costas Kirgoussios
// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
//
// Source-available software. It is NOT open source.
// Licensed under the PolyForm Noncommercial License 1.0.0 (LICENSE) together
// with the additional terms in LICENSE-ADDENDUM (evaluation grant,
// anti-circumvention). See both files at the repository root.

//! The pore search engine.

#[macro_use]
extern crate anyhow;

pub mod cache;
pub mod common;
pub mod error;
pub mod file;
pub mod jq;
pub mod language;
pub mod layout;
pub mod limits;
pub mod location;
pub mod lock;
pub mod query;
pub mod roots;
pub mod safe_open;
pub mod search;
pub mod visibility;

pub use error::{Code, PoreError, Result};
pub use limits::Limits;
