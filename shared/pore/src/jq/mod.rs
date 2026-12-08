// Copyright 2026 Costas Kirgoussios
// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
//
// Source-available software. It is NOT open source.
// Licensed under the PolyForm Noncommercial License 1.0.0 (LICENSE) together
// with the additional terms in LICENSE-ADDENDUM (evaluation grant,
// anti-circumvention). See both files at the repository root.

//! The jq engine: compile a filter against a reviewed function set, then
//! stream its outputs, in a child process under limits.

pub mod engine;
mod protocol;
mod runner;
mod worker;

#[doc(hidden)]
pub use engine::compile_with_allow;
pub use engine::{
    function_names, JqEngine, JqError, ALLOWED_STD_FUNCTIONS, EXCLUDED_STD_FUNCTIONS,
};
#[doc(hidden)]
pub use runner::run_jq_with_child;
pub use runner::{run_jq, JqOutcome, WorkerCommand};
pub use worker::worker_main;
#[doc(hidden)]
pub use worker::{worker_main_with, worker_setup};
