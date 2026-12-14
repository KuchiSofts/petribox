//! `cargo xtask bench-start`: how long a default Ubuntu sandbox takes from
//! `petri run` until its desktop is up.

use serde_json::Value;
use std::fmt;
use std::path::{Path, PathBuf};
use std::process::Command;

const DEFAULT_RUNS: usize = 10;

/// Start times of a series of runs, in milliseconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Summary {
    pub median: u64,
    pub min: u64,
    pub max: u64,
    pub runs: usize,
}

impl fmt::Display for Summary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = |ms: u64| ms as f64 / 1000.0;
        write!(
            f,
            "start time over {} runs: median {:.1} s, minimum {:.1} s, maximum {:.1} s",
            self.runs,
            s(self.median),
            s(self.min),
            s(self.max)
        )
    }
}

/// How a series is run.
#[derive(Debug, PartialEq)]
pub struct Options {
    pub runs: usize,
    /// Start the sandboxes with no window.
    pub headless: bool,
}

const USAGE: &str = "usage: cargo xtask bench-start [--runs 10] [--headless]";

/// `--runs N` (10 when not given) and `--headless`, in any order. When a
/// flag is given twice, the last one counts.
pub fn parse_runs(args: &[String]) -> Result<Options, String> {
    let mut options = Options {
        runs: DEFAULT_RUNS,
        headless: false,
    };
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        match arg.as_str() {
            "--headless" => options.headless = true,
            "--runs" => {
                let count = rest.next().ok_or(USAGE)?;
                options.runs = match count.parse() {
                    Ok(runs) if runs > 0 => runs,
                    _ => return Err(format!("--runs takes a number from 1 up, not `{count}`")),
                };
            }
            _ => return Err(format!("unknown argument `{arg}`\n{USAGE}")),
        }
    }
    Ok(options)
}

pub fn summarize(values: &[u64]) -> Option<Summary> {
    let mut sorted = values.to_vec();
    sorted.sort_unstable();
    let (min, max) = (*sorted.first()?, *sorted.last()?);
    let middle = sorted.len() / 2;
    let median = if sorted.len() % 2 == 1 {
        sorted[middle]
    } else {
        (sorted[middle - 1] + sorted[middle]) / 2
    };
    Some(Summary {
        median,
        min,
        max,
        runs: sorted.len(),
    })
}

/// The id and the start time in what `petri run --detach --json` printed.
pub fn started(stdout: &str) -> Result<(String, u64), String> {
    let status: Value = serde_json::from_str(stdout.trim())
        .map_err(|_| format!("petri printed no JSON: {}", stdout.trim()))?;
    if let Some(message) = status["error"]["message"].as_str() {
        return Err(message.to_string());
    }
    let id = status["id"].as_str().ok_or("petri reported no id")?;
    let start_ms = status["start_ms"]
        .as_u64()
        .ok_or_else(|| format!("sandbox {id} reported no start_ms"))?;
    Ok((id.to_string(), start_ms))
}

fn release_binary(root: &Path) -> Result<PathBuf, String> {
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let built = Command::new(cargo)
        .current_dir(root)
        .args(["build", "--release", "-p", "petribox-cli"])
        .status()
        .map_err(|e| format!("cargo did not start: {e}"))?;
    if !built.success() {
        return Err("the release build failed".to_string());
    }
    let name = format!("petri{}", std::env::consts::EXE_SUFFIX);
    Ok(root.join("target").join("release").join(name))
}

/// Starts one sandbox, closes it again and gives its start time.
fn one_start(petri: &Path, headless: bool) -> Result<u64, String> {
    let mut run = Command::new(petri);
    run.args(["run", "ubuntu", "--detach", "--json"]);
    if headless {
        run.arg("--headless");
    }
    let run = run
        .output()
        .map_err(|e| format!("petri did not start: {e}"))?;
    let (id, start_ms) = started(&String::from_utf8_lossy(&run.stdout))?;
    let stop = Command::new(petri)
        .args(["stop", &id])
        .output()
        .map_err(|e| format!("petri did not start: {e}"))?;
    if !stop.status.success() {
        let said = String::from_utf8_lossy(&stop.stderr);
        return Err(format!("sandbox {id} did not stop: {}", said.trim()));
    }
    Ok(start_ms)
}

/// Measures `runs` starts after one that is thrown away, and prints them.
pub fn bench_start(root: &Path, args: &[String]) -> Result<Summary, String> {
    let Options { runs, headless } = parse_runs(args)?;
    let petri = release_binary(root)?;
    println!("warm-up: {} ms (not counted)", one_start(&petri, headless)?);
    let mut times = Vec::with_capacity(runs);
    for run in 1..=runs {
        let start_ms = one_start(&petri, headless)?;
        println!("run {run}: {start_ms} ms");
        times.push(start_ms);
    }
    let summary = summarize(&times).expect("at least one run");
    println!("{summary}");
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|a| a.to_string()).collect()
    }

    #[test]
    fn ten_runs_unless_told_otherwise() {
        assert_eq!(parse_runs(&args(&[])).unwrap().runs, 10);
        assert_eq!(parse_runs(&args(&["--runs", "3"])).unwrap().runs, 3);
    }

    #[test]
    fn headless_runs_open_no_window() {
        assert!(!parse_runs(&args(&[])).unwrap().headless);
        for given in [
            &["--headless"][..],
            &["--runs", "3", "--headless"],
            &["--headless", "--runs", "3"],
        ] {
            let options = parse_runs(&args(given)).unwrap();
            assert!(options.headless, "{given:?}");
        }
        assert_eq!(
            parse_runs(&args(&["--headless", "--runs", "3"]))
                .unwrap()
                .runs,
            3
        );
    }

    #[test]
    fn a_bad_run_count_is_refused() {
        for bad in [
            &["--runs"][..],
            &["--runs", "0"],
            &["--runs", "x"],
            &["--fast"],
        ] {
            assert!(parse_runs(&args(bad)).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn the_median_of_an_odd_count_is_the_middle_value() {
        let s = summarize(&[9000, 7000, 8000]).unwrap();
        assert_eq!((s.median, s.min, s.max, s.runs), (8000, 7000, 9000, 3));
    }

    #[test]
    fn the_median_of_an_even_count_is_between_the_middle_two() {
        let s = summarize(&[10, 40, 20, 30]).unwrap();
        assert_eq!((s.median, s.min, s.max), (25, 10, 40));
        assert!(summarize(&[]).is_none());
    }

    #[test]
    fn a_ready_sandbox_gives_its_id_and_start_time() {
        let out = r#"{"id":"ab12cd","state":"ready","start_ms":8449,"pid":1}"#;
        assert_eq!(started(out), Ok(("ab12cd".to_string(), 8449)));
    }

    #[test]
    fn a_failed_start_gives_the_message_of_petri() {
        let out = r#"{"error":{"code":"missing_image","message":"No ubuntu image."}}"#;
        assert_eq!(started(out), Err("No ubuntu image.".to_string()));
        let no_time = r#"{"id":"ab12cd","state":"starting","start_ms":null}"#;
        assert!(started(no_time).unwrap_err().contains("start_ms"));
        assert!(started("not json").is_err());
    }

    #[test]
    fn the_summary_is_printed_in_seconds() {
        let s = summarize(&[12_340, 11_900, 13_049]).unwrap();
        assert_eq!(
            s.to_string(),
            "start time over 3 runs: median 12.3 s, minimum 11.9 s, maximum 13.0 s"
        );
    }
}
