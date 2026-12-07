//! `vsb list`: the sandboxes that are running.

use crate::cmd::{REQUEST_TIMEOUT, data_paths};
use crate::output;
use vsb_core::Result;
use vsb_core::control::{Request, Status, request};
use vsb_core::rundir::{LOCKLESS_GRACE, list_ids, sweep};

#[derive(clap::Args)]
pub struct Args {
    /// Print JSON
    #[arg(long)]
    pub json: bool,
}

pub fn run(args: &Args) -> Result<bool> {
    let paths = data_paths()?;
    sweep(&paths, LOCKLESS_GRACE)?;
    let mut all = Vec::new();
    for id in list_ids(&paths)? {
        // A sandbox that does not answer is on its way out, or it died a
        // moment ago and the next sweep takes its folder.
        if let Ok(status) = request(&paths.run().join(&id), &Request::Status, REQUEST_TIMEOUT) {
            all.push(status);
        }
    }
    if args.json {
        output::print_json(&all);
    } else {
        output::say(&table(&all));
    }
    Ok(true)
}

fn uptime(seconds: u64) -> String {
    let (hours, minutes, rest) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if hours > 0 {
        format!("{hours}h {minutes:02}m")
    } else if minutes > 0 {
        format!("{minutes}m {rest:02}s")
    } else {
        format!("{rest}s")
    }
}

fn table(all: &[Status]) -> String {
    if all.is_empty() {
        return "No sandboxes are running.\n".to_string();
    }
    let mut rows = vec![["ID", "OS", "STATE", "UPTIME", "KEPT"].map(String::from)];
    for status in all {
        rows.push([
            status.id.clone(),
            status.os.to_string(),
            status.state.as_str().to_string(),
            uptime(status.uptime_s),
            status.persist.clone().unwrap_or_else(|| "-".to_string()),
        ]);
    }
    let width = |column: usize| rows.iter().map(|row| row[column].len()).max().unwrap_or(0);
    let widths: Vec<usize> = (0..5).map(width).collect();
    let mut text = String::new();
    for row in &rows {
        let cells: Vec<String> = (0..5)
            .map(|i| format!("{:<1$}", row[i], widths[i]))
            .collect();
        text.push_str(cells.join("  ").trim_end());
        text.push('\n');
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use vsb_core::control::State;
    use vsb_core::spec::GuestOs;

    fn status(id: &str, state: State, uptime_s: u64, persist: Option<&str>) -> Status {
        Status {
            id: id.into(),
            os: GuestOs::Ubuntu,
            state,
            persist: persist.map(String::from),
            pid: 1,
            supervisor_pid: 2,
            headless: false,
            start_ms: None,
            facts: None,
            uptime_s,
        }
    }

    #[test]
    fn the_table_has_one_row_per_sandbox() {
        let all = [
            status("3fa9c2d1", State::Ready, 125, None),
            status("0b1c2d3e", State::Unresponsive, 7, Some("box-1")),
        ];
        assert_eq!(
            table(&all),
            "ID        OS      STATE         UPTIME  KEPT\n\
             3fa9c2d1  ubuntu  ready         2m 05s  -\n\
             0b1c2d3e  ubuntu  unresponsive  7s      box-1\n"
        );
    }

    #[test]
    fn an_empty_table_says_so() {
        assert_eq!(table(&[]), "No sandboxes are running.\n");
    }

    #[test]
    fn uptime_in_words() {
        for (seconds, text) in [
            (0, "0s"),
            (59, "59s"),
            (60, "1m 00s"),
            (3599, "59m 59s"),
            (3600, "1h 00m"),
            (90_000, "25h 00m"),
        ] {
            assert_eq!(uptime(seconds), text);
        }
    }
}
