// Copyright 2026 Costas Kirgoussios
// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
//
// Source-available software. It is NOT open source.
// Licensed under the PolyForm Noncommercial License 1.0.0 (LICENSE) together
// with the additional terms in LICENSE-ADDENDUM (evaluation grant,
// anti-circumvention). See both files at the repository root.

//! `mock-rtk-cc` — a stand-in for the real `rtk`, used by the e2e tests.
//!
//! The plugin's contract is entirely about how it talks to an external binary:
//! what it sends, what it accepts back, and how it behaves when that binary
//! misbehaves. Testing that against the *real* rtk would make the suite depend
//! on rtk being installed (it is not, on CI) and on rtk's rules never changing.
//! So the tests point `RTK_BIN` at this instead.
//!
//! It reproduces the behaviours observed from rtk 0.45.0, including the one
//! that matters most: an already-rewritten command produces **empty stdout and
//! exit 0**, which is how rtk signals "nothing to do".
//!
//! `MOCK_RTK_MODE` forces the failure modes the plugin must survive:
//!   `fail`    — exit non-zero
//!   `garbage` — exit 0 but write prose to stdout instead of JSON
//!   `silent`  — exit 0 with no output at all
//!   `allow` / `deny` — attach that `permissionDecision` to every rewrite

use std::io::Read;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mode = std::env::var("MOCK_RTK_MODE").unwrap_or_default();

    if mode == "fail" {
        eprintln!("mock-rtk-cc: simulated failure");
        std::process::exit(1);
    }

    // Global flags may precede the subcommand; ignore them when dispatching,
    // but echo them back so tests can assert they were forwarded.
    let mut positional = Vec::new();
    let mut flags = Vec::new();
    let mut past_dash_dash = false;
    for arg in &args {
        if past_dash_dash {
            positional.push(arg);
        } else if arg == "--" {
            past_dash_dash = true;
        } else if arg.starts_with("--") {
            flags.push(arg);
        } else if arg.starts_with('-') {
            eprintln!("mock-rtk-cc: unexpected flag {} before --", arg);
            std::process::exit(2);
        } else {
            positional.push(arg);
        }
    }

    match positional.first().map(|s| s.as_str()) {
        Some("hook") => match positional.get(1).map(|s| s.as_str()) {
            Some("claude") => hook_claude(&mode),
            Some("check") => {
                let command = positional.get(2).map(|s| s.as_str()).unwrap_or("");
                println!("rtk {command}");
            }
            other => {
                eprintln!("mock-rtk-cc: unknown hook subcommand {other:?}");
                std::process::exit(2);
            }
        },
        Some("gain") => println!("MOCK gain {}", render(&positional[1..], &flags)),
        Some("discover") => println!("MOCK discover {}", render(&positional[1..], &flags)),
        Some("proxy") => println!("MOCK proxy {}", render(&positional[1..], &flags)),
        other => {
            eprintln!("mock-rtk-cc: unknown command {other:?}");
            std::process::exit(2);
        }
    }
}

/// Emulate `rtk hook claude`: read the PreToolUse event, rewrite `cmd` to
/// `rtk cmd` — unless it is already rewritten, or is a line rtk declines, in
/// which case say nothing.
fn hook_claude(mode: &str) {
    let mut input = String::new();
    let _ = std::io::stdin().read_to_string(&mut input);

    if mode == "silent" {
        return;
    }
    if mode == "garbage" {
        println!("mock-rtk-cc: this is not JSON");
        return;
    }

    let Ok(mut event) = serde_json::from_str::<serde_json::Value>(&input) else {
        return;
    };
    let Some(command) = event["tool_input"]["command"].as_str().map(str::to_string) else {
        return;
    };
    // The idempotency property probed against the real rtk: feeding back an
    // already-rewritten command is a no-op.
    if command.starts_with("rtk ") {
        return;
    }
    // rtk 1.4.0 declines a whole line when any part of it uses one of these
    // constructs (issue #191). The mock keeps that behaviour so the hook's
    // per-segment fallback has something to fall back from.
    if ["$(", "`", "<<", " > ", "("]
        .iter()
        .any(|c| command.contains(c))
    {
        return;
    }
    // Nor does it touch a command it has no rule for.
    if command.starts_with("echo ") || command.starts_with("cd ") {
        return;
    }

    // Like the real thing, echo the rest of `tool_input` back unchanged.
    let mut updated = event["tool_input"].take();
    updated["command"] = serde_json::Value::String(format!("rtk {command}"));
    let mut output = serde_json::json!({
        "hookEventName": "PreToolUse",
        "permissionDecisionReason": "RTK auto-rewrite",
        "updatedInput": updated,
    });
    // `MOCK_RTK_MODE=allow` / `deny` attach a permission decision, which the
    // real rtk does not do today but the hook must not mishandle if it starts.
    if mode == "allow" || mode == "deny" {
        output["permissionDecision"] = serde_json::Value::String(mode.to_string());
    }
    println!("{}", serde_json::json!({ "hookSpecificOutput": output }));
}

fn render(positional: &[&String], flags: &[&String]) -> String {
    let mut parts: Vec<String> = positional.iter().map(|s| s.to_string()).collect();
    parts.extend(flags.iter().map(|s| s.to_string()));
    parts.join(" ")
}
