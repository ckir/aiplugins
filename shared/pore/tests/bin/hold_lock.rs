// Copyright 2026 Costas Kirgoussios
// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
//
// Source-available software. It is NOT open source.
// Licensed under the PolyForm Noncommercial License 1.0.0 (LICENSE) together
// with the additional terms in LICENSE-ADDENDUM (evaluation grant,
// anti-circumvention). See both files at the repository root.

//! Test helper: `pore-hold-lock <locks_dir> <dir> <shared|exclusive>` takes that
//! lock through the engine with a 5 s deadline, prints `locked`, then blocks
//! reading stdin and exits when a line or the end of input arrives.

use std::io::{BufRead, Write};
use std::path::Path;
use std::time::{Duration, Instant};

use pore::lock::{acquire, Mode};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let [_, locks_dir, dir, mode] = args.as_slice() else {
        eprintln!("usage: pore-hold-lock <locks_dir> <dir> <shared|exclusive>");
        std::process::exit(2);
    };
    let mode = match mode.as_str() {
        "shared" => Mode::Shared,
        "exclusive" => Mode::Exclusive,
        other => {
            eprintln!("unknown mode {other}");
            std::process::exit(2);
        }
    };
    let deadline = Instant::now() + Duration::from_secs(5);
    let _guard = match acquire(Path::new(locks_dir), Path::new(dir), mode, deadline) {
        Ok(guard) => guard,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    };
    println!("locked");
    std::io::stdout().flush().expect("flush");
    let mut line = String::new();
    let _ = std::io::stdin().lock().read_line(&mut line);
}
