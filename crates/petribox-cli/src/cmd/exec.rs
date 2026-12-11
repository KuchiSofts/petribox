//! `petri exec`: runs a program in a sandbox, prints what it prints, and
//! exits with its exit code. What the guest prints is untrusted, so
//! terminal commands are removed before it reaches this terminal.

use crate::cmd::{data_paths, run_dir_of};
use crate::output;
use petribox_core::control::run_program;
use petribox_core::engine::{RUN_TIMEOUT_S, RunEvent, RunReport, RunRequest};
use petribox_core::text::for_terminal;
use petribox_core::{Error, Result};
use serde_json::json;
use std::io::Write;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// `petri` itself failed, as opposed to the program.
pub const PETRI_FAILED: u8 = 125;
/// The program ran past its time limit.
pub const TIMED_OUT: u8 = 124;
/// Ctrl+C ended the program.
pub const INTERRUPTED: u8 = 130;

#[derive(clap::Args)]
pub struct Args {
    /// The id that `petri list` shows
    pub id: String,
    /// A folder in the guest user's home to run in, such as Desktop
    #[arg(long)]
    pub cwd: Option<String>,
    /// End the program after this many seconds
    #[arg(long, default_value_t = RUN_TIMEOUT_S)]
    pub timeout: u32,
    /// End the program once it has printed this much, such as 16M or 512K
    #[arg(long, default_value = "16M", value_parser = parse_size)]
    pub max_output: u64,
    /// Print JSON lines instead of the program's output
    #[arg(long)]
    pub json: bool,
    /// The program and its arguments, after `--`
    #[arg(required = true, last = true)]
    pub command: Vec<String>,
}

/// Reads sizes such as `512K`, `16M` or `1G` as bytes.
pub fn parse_size(text: &str) -> std::result::Result<u64, String> {
    let bad = || format!("write a size such as 512K, 16M or 1G, not {text:?}");
    let (digits, factor) = match text.as_bytes().last() {
        Some(b'K') => (&text[..text.len() - 1], 1024),
        Some(b'M') => (&text[..text.len() - 1], 1024 * 1024),
        Some(b'G') => (&text[..text.len() - 1], 1024 * 1024 * 1024),
        _ => (text, 1),
    };
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(bad());
    }
    let number: u64 = digits.parse().map_err(|_| bad())?;
    number
        .checked_mul(factor)
        .filter(|bytes| *bytes <= 64 * 1024 * 1024 * 1024)
        .ok_or_else(bad)
}

/// The exit code `petri exec` gives for how the program ended.
pub fn exit_code(report: &RunReport) -> u8 {
    match (report.timed_out, report.code, report.signal) {
        (true, _, _) => TIMED_OUT,
        (false, Some(code), _) => code.rem_euclid(256) as u8,
        (false, None, Some(signal)) => 128u8.saturating_add(signal.clamp(0, 127) as u8),
        (false, None, None) => PETRI_FAILED,
    }
}

pub fn run(args: &Args) -> ExitCode {
    match follow(args) {
        Ok(code) => ExitCode::from(code),
        Err(error) => {
            if args.json {
                output::say(&format!("{}\n", output::error_json(&error)));
            } else {
                eprintln!("error: {}", petribox_core::paths::scrub(&error.to_string()));
            }
            ExitCode::from(PETRI_FAILED)
        }
    }
}

fn follow(args: &Args) -> Result<u8> {
    let run_dir = run_dir_of(&data_paths()?, &args.id)?;
    let request = RunRequest {
        argv: args.command.clone(),
        cwd: args.cwd.clone(),
        timeout_s: args.timeout,
        max_output: args.max_output,
    };
    // Ctrl+C ends the program in the sandbox too.
    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    ctrlc::set_handler(move || flag.store(true, Ordering::SeqCst))
        .map_err(|e| Error::io("setting up Ctrl+C", std::io::Error::other(e)))?;
    let (mut out, mut err) = (std::io::stdout(), std::io::stderr());
    let json = args.json;
    let report = run_program(&run_dir, &request, &mut |event| {
        match event {
            RunEvent::Started { pid } if json => {
                output::print_json(&json!({"started": {"pid": pid}}))
            }
            RunEvent::Output { err: is_err, text } if json => {
                output::print_json(&json!({"out": {"err": is_err, "text": text}}));
            }
            RunEvent::Output { err: true, text } => {
                let _ = err.write_all(for_terminal(text).as_bytes());
                let _ = err.flush();
            }
            RunEvent::Output { err: false, text } => {
                let _ = out.write_all(for_terminal(text).as_bytes());
                let _ = out.flush();
            }
            RunEvent::Started { .. } | RunEvent::Tick => {}
        }
        !stop.load(Ordering::SeqCst)
    });
    let report = match report {
        Err(Error::Cancelled) => return Ok(INTERRUPTED),
        other => other?,
    };
    if json {
        output::print_json(&json!({"report": report}));
    } else if report.output_cut {
        eprintln!("petri: the program printed more than the output limit and was ended");
    } else if report.timed_out {
        eprintln!(
            "petri: the program ran past its {} s limit and was ended",
            args.timeout
        );
    }
    Ok(exit_code(&report))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(code: Option<i32>, signal: Option<i32>, timed_out: bool) -> RunReport {
        RunReport {
            pid: 1,
            code,
            signal,
            timed_out,
            output_cut: false,
        }
    }

    #[test]
    fn the_program_s_exit_code_passes_through() {
        assert_eq!(exit_code(&report(Some(0), None, false)), 0);
        assert_eq!(exit_code(&report(Some(3), None, false)), 3);
        assert_eq!(exit_code(&report(Some(255), None, false)), 255);
        // Codes past one byte wrap the way a shell shows them.
        assert_eq!(exit_code(&report(Some(256 + 7), None, false)), 7);
    }

    #[test]
    fn a_time_limit_or_signal_has_its_own_code() {
        assert_eq!(exit_code(&report(None, Some(9), true)), TIMED_OUT);
        assert_eq!(exit_code(&report(None, Some(15), false)), 128 + 15);
        assert_eq!(exit_code(&report(None, None, false)), PETRI_FAILED);
    }

    #[test]
    fn sizes() {
        assert_eq!(parse_size("16M"), Ok(16 * 1024 * 1024));
        assert_eq!(parse_size("512K"), Ok(512 * 1024));
        assert_eq!(parse_size("1G"), Ok(1024 * 1024 * 1024));
        assert_eq!(parse_size("2048"), Ok(2048));
        for bad in ["", "M", "-1M", "1T", "99999999999G"] {
            assert!(parse_size(bad).is_err(), "{bad}");
        }
    }
}
