// Copyright 2026 Costas Kirgoussios
// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
//
// Source-available software. It is NOT open source.
// Licensed under the PolyForm Noncommercial License 1.0.0 (LICENSE) together
// with the additional terms in LICENSE-ADDENDUM (evaluation grant,
// anti-circumvention). See both files at the repository root.

//! Engine limits and their defaults: measured on Linux 2026-12-07, see spec
//! section 14.

use std::time::Duration;

/// Limits on one search. Measured on Linux 2026-12-07, see spec section 14
/// (the file, size, deadline and cache limits against the index measurement);
/// Windows and macOS are not measured.
#[derive(Debug, Clone)]
pub struct Limits {
    pub max_files: usize,
    pub max_file_bytes: u64,
    pub max_lines_per_hit: usize,
    pub default_limit: usize,
    pub max_limit: usize,
    pub max_output_bytes: usize,
    pub deadline: Duration,
    pub cache_budget_bytes: u64,
    pub writer_bytes: usize,
    pub walk_threads: usize,
    pub jq: JqLimits,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            max_files: 50_000,
            max_file_bytes: 1_048_576,
            max_lines_per_hit: 20,
            default_limit: 20,
            max_limit: 100,
            max_output_bytes: 200_000,
            deadline: Duration::from_secs(30),
            cache_budget_bytes: 536_870_912,
            writer_bytes: 50_000_000,
            walk_threads: 0,
            jq: JqLimits::default(),
        }
    }
}

/// Limits on the jq post-filter.
#[derive(Debug, Clone)]
pub struct JqLimits {
    pub max_items: usize,
    pub max_bytes: usize,
    pub max_line_bytes: usize,
    pub max_filter_bytes: usize,
    pub max_input_bytes: usize,
    pub memory_bytes: u64,
    pub timeout: Duration,
}

impl Default for JqLimits {
    fn default() -> Self {
        JqLimits {
            max_items: 1000,
            max_bytes: 262_144,
            max_line_bytes: 65_536,
            max_filter_bytes: 4096,
            max_input_bytes: 1_048_576,
            memory_bytes: 536_870_912,
            timeout: Duration::from_secs(5),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_limits_keep_default_below_max() {
        let l = Limits::default();
        assert!(l.default_limit <= l.max_limit);
        assert_eq!(l.max_limit, 100);
    }
}
