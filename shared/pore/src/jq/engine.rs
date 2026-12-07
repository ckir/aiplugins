// Copyright 2026 Costas Kirgoussios
// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
//
// Source-available software. It is NOT open source.
// Licensed under the PolyForm Noncommercial License 1.0.0 (LICENSE) together
// with the additional terms in LICENSE-ADDENDUM (evaluation grant,
// anti-circumvention). See both files at the repository root.

//! Compilation and streaming evaluation of jq filters on `jaq`.
//!
//! The function set is the natives of `jaq-core`, the allow-listed natives of
//! `jaq-std` and the natives of `jaq-json`, plus the jq-level definitions of
//! all three. The `jaq-std` natives come from an explicit allow-list of names
//! (fail closed): a function that a later `jaq-std` adds is absent until
//! someone reviews it and lists it. `env` is never listed. The `jaq-core` and
//! `jaq-json` natives are not filtered; tests pin their names so that a
//! version bump that adds one fails until it is reviewed. The engine never
//! calls `jaq_core::unwrap_valr`, which ends the process on `halt`
//! (`jaq-core-3.1.2 src/val.rs:39-47`); `halt` is reported as an error.

use std::ops::ControlFlow;

use jaq_core::load::{Arena, File, Loader};
use jaq_core::{data, Compiler, Ctx, Vars};
use jaq_json::Val;

/// Why a filter did not compile or did not finish.
#[derive(Debug)]
pub enum JqError {
    /// The filter has a syntax error or uses an undefined function or variable.
    Compile(String),
    /// The filter raised an error while running.
    Runtime(String),
    /// The filter called `halt(n)`; nothing was ended.
    Halt(i32),
}

impl std::fmt::Display for JqError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            JqError::Compile(m) => write!(f, "jq compile error: {m}"),
            JqError::Runtime(m) => write!(f, "jq runtime error: {m}"),
            JqError::Halt(code) => write!(f, "jq filter halted with code {code}"),
        }
    }
}

impl std::error::Error for JqError {}

/// `jaq-std` native functions a filter must never call, sorted. Each name is
/// deliberately excluded, not merely unreviewed:
/// - `env`: returns every variable of the process environment
///   (`jaq-std-3.0.4 src/lib.rs:585-590`).
/// - `localtime` and `strflocaltime`: read the `TZ` variable and
///   `/etc/localtime` through jiff (`jiff-0.2.46 src/tz/system/mod.rs:212`),
///   so a filter could learn the host's time zone. `gmtime` and `strftime`
///   (UTC) stay.
pub const EXCLUDED_STD_FUNCTIONS: &[&str] = &["env", "localtime", "strflocaltime"];

/// The reviewed native function names of `jaq-std` 3.0.4 that a filter may
/// call, sorted. A test requires this list to equal the names of
/// `jaq_std::funs()` minus [`EXCLUDED_STD_FUNCTIONS`], so a function a later
/// `jaq-std` adds is absent until it is reviewed for I/O, environment, clock,
/// time-zone or process access and listed here.
///
/// `now` reads the system clock and stays. `debug_empty` and `stderr_empty` go
/// through the `log` facade and print nothing unless a logger is installed.
/// `strptime` with `%V` or `%Q` makes jiff initialise its zoneinfo database
/// (`jiff-0.2.46 src/fmt/strtime/mod.rs:1482-1483`): it reads `TZDIR`, lists
/// `/usr/share/zoneinfo` and reads a TZif file
/// (`src/tz/db/zoneinfo/enabled.rs:43-72`). That is read-only public data at
/// paths the caller does not control, but the process that runs the engine
/// must tolerate it.
pub const ALLOWED_STD_FUNCTIONS: &[&str] = &[
    "acos",
    "acosh",
    "ascii_downcase",
    "ascii_upcase",
    "asin",
    "asinh",
    "atan",
    "atan2",
    "atanh",
    "cbrt",
    "ceil",
    "copysign",
    "cos",
    "cosh",
    "debug_empty",
    "decode_base64",
    "decode_uri",
    "encode_base64",
    "encode_uri",
    "endswith",
    "erf",
    "erfc",
    "escape_html",
    "escape_sh",
    "exp",
    "exp10",
    "exp2",
    "explode",
    "expm1",
    "fabs",
    "fdim",
    "floor",
    "fma",
    "fmax",
    "fmin",
    "fmod",
    "frexp",
    "fromdateiso8601",
    "gmtime",
    "group_by",
    "halt",
    "hypot",
    "ilogb",
    "implode",
    "j0",
    "j1",
    "jn",
    "ldexp",
    "lgamma",
    "log",
    "log10",
    "log1p",
    "log2",
    "ltrim",
    "ltrimstr",
    "matches",
    "max_by_or_empty",
    "min_by_or_empty",
    "mktime",
    "modf",
    "nearbyint",
    "nextafter",
    "now",
    "pow",
    "remainder",
    "reverse",
    "rint",
    "round",
    "rtrim",
    "rtrimstr",
    "scalbln",
    "sin",
    "sinh",
    "sort",
    "sort_by",
    "split_",
    "split_matches",
    "sqrt",
    "startswith",
    "stderr_empty",
    "strftime",
    "strptime",
    "tan",
    "tanh",
    "tgamma",
    "todateiso8601",
    "trim",
    "trunc",
    "unescape_html",
    "utf8bytelength",
    "y0",
    "y1",
    "yn",
];

/// A compiled jq filter that can be run against JSON values.
///
/// Its function set is the `jaq-core` natives, the allow-listed `jaq-std`
/// natives and the `jaq-json` natives (see [`function_names`]).
///
/// The engine has no time, memory or recursion bound of its own: run it only
/// inside the capped child process.
pub struct JqEngine {
    filter: jaq_core::Filter<data::JustLut<Val>>,
}

impl std::fmt::Debug for JqEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The compiled filter holds native function pointers that cannot be printed.
        f.debug_struct("JqEngine").finish_non_exhaustive()
    }
}

/// The native functions a filter may call: jaq-core's, jaq-json's (`length`,
/// `has`, `contains`, `indices`, `bsearch`, `tojson`, `fromjson`, `tobytes`;
/// pure value functions, pinned by a test) and the allowed `jaq-std` ones.
fn native_functions<'a>(
    allow: &'a [&str],
) -> impl Iterator<Item = jaq_core::native::Fun<data::JustLut<Val>>> + 'a {
    jaq_core::funs::<data::JustLut<Val>>()
        .chain(jaq_json::funs::<data::JustLut<Val>>())
        .chain(jaq_std::funs::<data::JustLut<Val>>().filter(move |f| allow.contains(&f.0)))
}

/// The sorted, deduplicated names of the native functions a filter may call.
pub fn function_names() -> Vec<String> {
    let mut names: Vec<String> = native_functions(ALLOWED_STD_FUNCTIONS)
        .map(|f| f.0.to_string())
        .collect();
    names.sort();
    names.dedup();
    names
}

/// Compile with an explicit allow-list. A test seam: use [`JqEngine::compile`].
///
/// # Errors
/// Returns [`JqError::Compile`] if the filter does not load or compile.
#[doc(hidden)]
pub fn compile_with_allow(filter: &str, allow: &[&str]) -> Result<JqEngine, JqError> {
    let program = File {
        code: filter,
        path: (),
    };
    let defs = jaq_core::defs()
        .chain(jaq_std::defs())
        .chain(jaq_json::defs());
    let funs = native_functions(allow);

    let loader = Loader::new(defs);
    let arena = Arena::default();
    let modules = loader
        .load(&arena, program)
        .map_err(|errs| JqError::Compile(format!("{errs:?}")))?;

    // `import "f" as $d;` binds a variable that the engine never supplies
    // (`Vars::new([])`); left alone, running the filter would panic at
    // `jaq-core-3.1.2 src/filter.rs:549`. `include` is already refused by the
    // loader's read stub. `load::import` visits exactly the data imports.
    jaq_core::load::import(&modules, |_| Err("data import not supported".to_string()))
        .map_err(|errs| JqError::Compile(format!("{errs:?}")))?;

    let filter = Compiler::default()
        .with_funs(funs)
        .compile(modules)
        .map_err(|errs| JqError::Compile(format!("{errs:?}")))?;

    Ok(JqEngine { filter })
}

impl JqEngine {
    /// Compile a jq filter string against [`ALLOWED_STD_FUNCTIONS`].
    ///
    /// # Errors
    /// Returns [`JqError::Compile`] if the filter fails to load (syntax error)
    /// or to compile (for example an undefined function or variable).
    pub fn compile(filter: &str) -> Result<Self, JqError> {
        compile_with_allow(filter, ALLOWED_STD_FUNCTIONS)
    }

    /// Run the filter on `input`, handing each output to `sink` as it is
    /// produced; stops when the sink returns `Break`.
    ///
    /// The engine bounds neither time, memory nor recursion (see [`JqEngine`]).
    ///
    /// # Errors
    /// [`JqError::Runtime`] when the input or an output cannot be converted or
    /// the filter raises an error; an output that is not JSON (`NaN`, an
    /// infinity) ends the stream with `Runtime`;
    /// [`JqError::Halt`] when it calls `halt(n)`.
    pub fn run_stream(
        &self,
        input: serde_json::Value,
        sink: &mut dyn FnMut(serde_json::Value) -> ControlFlow<()>,
    ) -> Result<(), JqError> {
        let input_val: Val = serde_json::from_value(input)
            .map_err(|e| JqError::Runtime(format!("failed to convert json to jaq: {e}")))?;

        let ctx = Ctx::<data::JustLut<Val>>::new(&self.filter.lut, Vars::new([]));
        for output in self.filter.id.run((ctx, input_val)) {
            match output {
                Ok(val) => {
                    // `Val` implements `Deserialize` but not `Serialize`, so the
                    // output goes through its JSON text, as upstream does.
                    let json: serde_json::Value =
                        serde_json::from_str(&val.to_string()).map_err(|e| {
                            JqError::Runtime(format!("failed to parse jaq output as json: {e}"))
                        })?;
                    if sink(json).is_break() {
                        return Ok(());
                    }
                }
                Err(exn) => {
                    return Err(match exn.get_halt() {
                        Ok(code) => JqError::Halt(code),
                        Err(exn) => match exn.get_err() {
                            Ok(err) => JqError::Runtime(err.to_string()),
                            Err(_) => JqError::Runtime("internal jq control flow".to_string()),
                        },
                    });
                }
            }
        }
        Ok(())
    }
}
