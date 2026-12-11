//! `petri watch`: records a guest process's CPU and memory over time, to
//! catch leaks and busy loops.

use crate::cmd::{data_paths, run_dir_of};
use crate::output;
use petribox_core::control::proc_stats;
use petribox_core::engine::ProcSample;
use petribox_core::{Error, Result};
use serde_json::json;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

#[derive(clap::Args)]
pub struct Args {
    /// The id that `petri list` shows
    pub id: String,
    /// The process id in the guest, as `petri exec --json` prints it
    pub pid: u32,
    /// Seconds between readings
    #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u64).range(1..=3600))]
    pub every: u64,
    /// Stop after this many seconds; by default, when the process ends
    #[arg(long = "for")]
    pub for_s: Option<u64>,
    /// Print one JSON line per reading
    #[arg(long)]
    pub json: bool,
}

/// The heading of the table `petri watch` prints.
pub const HEADING: &str = "   TIME   CPU %     MEMORY\n";

/// One row of the table: seconds since the start, CPU and memory.
pub fn row(seconds: u64, sample: &ProcSample) -> String {
    let time = format!("{}:{:02}", seconds / 60, seconds % 60);
    let mb = sample.rss_kb as f64 / 1024.0;
    format!("{time:>7}{:>8.1}{mb:>8.1} MB\n", sample.cpu_percent)
}

pub fn run(args: &Args) -> Result<bool> {
    let run_dir = run_dir_of(&data_paths()?, &args.id)?;
    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    ctrlc::set_handler(move || flag.store(true, Ordering::SeqCst))
        .map_err(|e| Error::io("setting up Ctrl+C", std::io::Error::other(e)))?;
    let began = Instant::now();
    let every = Duration::from_secs(args.every);
    let until = args.for_s.map(|s| began + Duration::from_secs(s));
    if !args.json {
        output::say(HEADING);
    }
    loop {
        let reading = Instant::now();
        let sample = proc_stats(&run_dir, args.pid)?;
        let seconds = began.elapsed().as_secs();
        if !sample.alive {
            if args.json {
                output::print_json(&json!({"t_s": seconds, "pid": args.pid, "alive": false}));
            } else {
                output::say(&format!("Process {} has ended.\n", args.pid));
            }
            return Ok(true);
        }
        if args.json {
            output::print_json(&json!({
                "t_s": seconds,
                "pid": sample.pid,
                "alive": true,
                "cpu_percent": sample.cpu_percent,
                "rss_kb": sample.rss_kb,
            }));
        } else {
            output::say(&row(seconds, &sample));
        }
        // Waits in small steps, so Ctrl+C and the end time act at once.
        while reading.elapsed() < every {
            if stop.load(Ordering::SeqCst) || until.is_some_and(|u| Instant::now() >= u) {
                return Ok(true);
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        if stop.load(Ordering::SeqCst) || until.is_some_and(|u| Instant::now() >= u) {
            return Ok(true);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(cpu: f32, rss_kb: u64) -> ProcSample {
        ProcSample {
            pid: 9,
            alive: true,
            cpu_percent: cpu,
            rss_kb,
        }
    }

    #[test]
    fn rows_line_up_under_the_heading() {
        assert_eq!(row(0, &sample(12.25, 2048)), "   0:00    12.2     2.0 MB\n");
        assert_eq!(
            row(75, &sample(150.0, 1_572_864)),
            "   1:15   150.0  1536.0 MB\n"
        );
        assert_eq!(row(3661, &sample(0.0, 0)), "  61:01     0.0     0.0 MB\n");
        assert_eq!(HEADING.len(), row(0, &sample(1.0, 1)).len());
    }
}
