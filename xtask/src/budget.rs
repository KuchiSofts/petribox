//! `cargo xtask budget`: runs the Petribox app with an Ubuntu sandbox for a
//! while, copies a 50 MB folder into it every 2 minutes, and checks the app
//! against its budgets: idle CPU under 1% of one core, memory under 200 MB,
//! and no growth (under 1 MB a minute) once the first 5 minutes are past.

use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

pub const IDLE_CPU_LIMIT: f64 = 1.0;
pub const MEMORY_LIMIT_MB: f64 = 200.0;
pub const GROWTH_LIMIT_MB_MIN: f64 = 1.0;
pub const WARM_UP_S: f64 = 5.0 * 60.0;
const SAMPLE_EVERY: Duration = Duration::from_secs(10);
const COPY_EVERY: Duration = Duration::from_secs(120);
const IDLE_FOR: Duration = Duration::from_secs(120);
const MB: f64 = 1024.0 * 1024.0;

/// One look at the app: when, its CPU time so far, its private memory.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sample {
    pub at_s: f64,
    pub cpu_ms: f64,
    pub private_bytes: u64,
}

/// How private memory grew after `after_s`, in MB a minute: the slope of a
/// straight line through those samples. `None` with fewer than two.
pub fn growth_mb_per_min(samples: &[Sample], after_s: f64) -> Option<f64> {
    let points: Vec<(f64, f64)> = samples
        .iter()
        .filter(|s| s.at_s >= after_s)
        .map(|s| (s.at_s / 60.0, s.private_bytes as f64 / MB))
        .collect();
    if points.len() < 2 {
        return None;
    }
    let n = points.len() as f64;
    let mean_x = points.iter().map(|p| p.0).sum::<f64>() / n;
    let mean_y = points.iter().map(|p| p.1).sum::<f64>() / n;
    let spread: f64 = points.iter().map(|p| (p.0 - mean_x).powi(2)).sum();
    if spread == 0.0 {
        return None;
    }
    let together: f64 = points.iter().map(|p| (p.0 - mean_x) * (p.1 - mean_y)).sum();
    Some(together / spread)
}

/// CPU use between two samples, in percent of one core.
pub fn cpu_percent(from: &Sample, to: &Sample) -> f64 {
    let wall_ms = (to.at_s - from.at_s) * 1000.0;
    if wall_ms <= 0.0 {
        return 0.0;
    }
    (to.cpu_ms - from.cpu_ms).max(0.0) / wall_ms * 100.0
}

#[derive(Debug, PartialEq)]
pub struct Verdict {
    pub idle_cpu_percent: f64,
    pub max_memory_mb: f64,
    pub growth_mb_per_min: Option<f64>,
    pub problems: Vec<String>,
}

/// Checks the run: `idle` are the samples of the quiet start, `all` every
/// sample of the run.
pub fn judge(idle: &[Sample], all: &[Sample]) -> Verdict {
    let idle_cpu_percent = match (idle.first(), idle.last()) {
        (Some(first), Some(last)) => cpu_percent(first, last),
        _ => 0.0,
    };
    let max_memory_mb = all
        .iter()
        .map(|s| s.private_bytes as f64 / MB)
        .fold(0.0, f64::max);
    let growth = growth_mb_per_min(all, WARM_UP_S);
    let mut problems = Vec::new();
    if idle_cpu_percent >= IDLE_CPU_LIMIT {
        problems.push(format!(
            "idle CPU is {idle_cpu_percent:.2}% of a core (limit {IDLE_CPU_LIMIT}%)"
        ));
    }
    if max_memory_mb >= MEMORY_LIMIT_MB {
        problems.push(format!(
            "memory reached {max_memory_mb:.0} MB (limit {MEMORY_LIMIT_MB} MB)"
        ));
    }
    if let Some(g) = growth
        && g >= GROWTH_LIMIT_MB_MIN
    {
        problems.push(format!(
            "memory grows {g:.2} MB a minute after the warm-up (limit {GROWTH_LIMIT_MB_MIN})"
        ));
    }
    Verdict {
        idle_cpu_percent,
        max_memory_mb,
        growth_mb_per_min: growth,
        problems,
    }
}

pub fn parse_minutes(args: &[String]) -> Result<u64, String> {
    match args {
        [] => Ok(30),
        [flag, n] if flag == "--minutes" => match n.parse::<u64>() {
            Ok(m) if m >= 7 => Ok(m),
            _ => Err("--minutes takes a whole number, 7 or more".into()),
        },
        _ => Err("usage: cargo xtask budget [--minutes 30]".into()),
    }
}

/// Runs the budget check and prints its numbers as JSON.
pub fn budget(root: &Path, args: &[String]) -> Result<Verdict, String> {
    let minutes = parse_minutes(args)?;
    let release = root.join("target").join("release");
    let (app, petri) = (release.join("Petribox.exe"), release.join("petri.exe"));
    build(root)?;
    if !running_ids(&petri)?.is_empty() {
        return Err("close every sandbox first, so the numbers are this run's".into());
    }
    let folder = copy_folder(root)?;
    let mut child = Command::new(&app)
        .args(["run", "ubuntu"])
        .spawn()
        .map_err(|e| format!("starting the app: {e}"))?;
    let result = measure(&mut child, &petri, &folder, minutes);
    if let Ok(ids) = running_ids(&petri) {
        for id in ids {
            let _ = Command::new(&petri).args(["stop", &id]).status();
        }
    }
    let _ = child.wait();
    let _ = std::fs::remove_dir_all(&folder);
    let (idle, all) = result?;
    let verdict = judge(&idle, &all);
    println!(
        "{}",
        serde_json::json!({
            "minutes": minutes,
            "samples": all.len(),
            "idle_cpu_percent": round(verdict.idle_cpu_percent),
            "max_memory_mb": round(verdict.max_memory_mb),
            "growth_mb_per_min": verdict.growth_mb_per_min.map(round),
            "problems": verdict.problems,
        })
    );
    Ok(verdict)
}

fn round(x: f64) -> f64 {
    (x * 100.0).round() / 100.0
}

fn build(root: &Path) -> Result<(), String> {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let built = Command::new(cargo)
        .current_dir(root)
        .args([
            "build",
            "--release",
            "-p",
            "petribox-cli",
            "-p",
            "petribox-gui",
        ])
        .status()
        .map_err(|e| format!("building: {e}"))?;
    built
        .success()
        .then_some(())
        .ok_or("the build failed".into())
}

/// The ids `petri list` shows.
fn running_ids(petri: &Path) -> Result<Vec<String>, String> {
    let out = Command::new(petri)
        .args(["list", "--json"])
        .output()
        .map_err(|e| format!("petri list: {e}"))?;
    let list: serde_json::Value =
        serde_json::from_slice(&out.stdout).map_err(|_| "petri list sent no JSON".to_string())?;
    Ok(list
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| s["id"].as_str().map(String::from))
        .collect())
}

/// 50 MB in five files, made once under target/.
fn copy_folder(root: &Path) -> Result<PathBuf, String> {
    let folder = root.join("target").join("budget-copy");
    std::fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
    let block: Vec<u8> = (0..10u32 << 20).map(|i| (i % 251) as u8).collect();
    for n in 1..=5 {
        std::fs::write(folder.join(format!("part-{n}.bin")), &block).map_err(|e| e.to_string())?;
    }
    Ok(folder)
}

/// The app's CPU time and private memory, read by PowerShell.
fn sample(pid: u32, began: Instant) -> Result<Sample, String> {
    let script = format!(
        "$p = Get-Process -Id {pid}; '{{0}} {{1}}' -f $p.TotalProcessorTime.TotalMilliseconds, $p.PrivateMemorySize64"
    );
    let out = Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .output()
        .map_err(|e| format!("reading the app's numbers: {e}"))?;
    let text = String::from_utf8_lossy(&out.stdout);
    let mut parts = text.split_whitespace();
    let cpu_ms = parts.next().and_then(|s| s.replace(',', ".").parse().ok());
    let private_bytes = parts.next().and_then(|s| s.parse().ok());
    match (cpu_ms, private_bytes) {
        (Some(cpu_ms), Some(private_bytes)) => Ok(Sample {
            at_s: began.elapsed().as_secs_f64(),
            cpu_ms,
            private_bytes,
        }),
        _ => Err("the app is gone".into()),
    }
}

type Samples = (Vec<Sample>, Vec<Sample>);

fn measure(
    child: &mut Child,
    petri: &Path,
    folder: &Path,
    minutes: u64,
) -> Result<Samples, String> {
    let pid = child.id();
    // Wait for the sandbox to be up, so the start is not counted as idle.
    let deadline = Instant::now() + Duration::from_secs(180);
    let id = loop {
        if let Some(id) = running_ids(petri)?.into_iter().next() {
            let out = Command::new(petri)
                .args(["list"])
                .output()
                .map_err(|e| e.to_string())?;
            if String::from_utf8_lossy(&out.stdout).contains(" ready ") {
                break id;
            }
        }
        if Instant::now() > deadline {
            return Err("the sandbox did not come up in 3 minutes".into());
        }
        std::thread::sleep(Duration::from_secs(2));
    };
    std::thread::sleep(Duration::from_secs(15));
    let began = Instant::now();
    let (mut idle, mut all) = (Vec::new(), Vec::new());
    let mut last_copy: Option<Instant> = None;
    while began.elapsed() < Duration::from_secs(minutes * 60) {
        let s = sample(pid, began)?;
        if began.elapsed() <= IDLE_FOR {
            idle.push(s);
        } else if last_copy.is_none_or(|at| at.elapsed() >= COPY_EVERY) {
            last_copy = Some(Instant::now());
            let copied = Command::new(petri)
                .args(["copy", &id])
                .arg(folder)
                .output()
                .map_err(|e| format!("petri copy: {e}"))?;
            if !copied.status.success() {
                return Err(format!(
                    "petri copy failed: {}",
                    String::from_utf8_lossy(&copied.stderr).trim()
                ));
            }
        }
        all.push(s);
        std::thread::sleep(SAMPLE_EVERY);
    }
    Ok((idle, all))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(min: f64, cpu_ms: f64, mb: f64) -> Sample {
        Sample {
            at_s: min * 60.0,
            cpu_ms,
            private_bytes: (mb * MB) as u64,
        }
    }

    #[test]
    fn growth_is_measured_after_warm_up() {
        // Memory climbs while the app warms up, then stays flat.
        let mut flat: Vec<_> = (0..=5)
            .map(|m| at(f64::from(m), 0.0, 80.0 + 8.0 * f64::from(m)))
            .collect();
        flat.extend((6..=30).map(|m| at(f64::from(m), 0.0, 120.0)));
        let g = growth_mb_per_min(&flat, WARM_UP_S).unwrap();
        assert!(g.abs() < 0.01, "{g}");
        // A leak of 2 MB a minute after the warm-up.
        let leak: Vec<_> = (0..=30)
            .map(|m| at(f64::from(m), 0.0, 100.0 + 2.0 * f64::from(m)))
            .collect();
        let g = growth_mb_per_min(&leak, WARM_UP_S).unwrap();
        assert!((g - 2.0).abs() < 0.01, "{g}");
        assert_eq!(
            growth_mb_per_min(&leak[..5], WARM_UP_S),
            None,
            "nothing after the warm-up"
        );
    }

    #[test]
    fn cpu_is_a_share_of_one_core() {
        assert!((cpu_percent(&at(0.0, 0.0, 1.0), &at(1.0, 600.0, 1.0)) - 1.0).abs() < 1e-9);
        assert_eq!(
            cpu_percent(&at(1.0, 5.0, 1.0), &at(1.0, 5.0, 1.0)),
            0.0,
            "no time passed"
        );
    }

    #[test]
    fn each_budget_is_checked() {
        let quiet: Vec<_> = (0..=2)
            .map(|m| at(f64::from(m), 10.0 * f64::from(m), 120.0))
            .collect();
        let fine: Vec<_> = (0..=30).map(|m| at(f64::from(m), 0.0, 120.0)).collect();
        let v = judge(&quiet, &fine);
        assert!(v.problems.is_empty(), "{v:?}");
        let busy: Vec<_> = (0..=2)
            .map(|m| at(f64::from(m), 1200.0 * f64::from(m), 120.0))
            .collect();
        assert_eq!(judge(&busy, &fine).problems.len(), 1, "2% idle CPU");
        let big: Vec<_> = (0..=30).map(|m| at(f64::from(m), 0.0, 230.0)).collect();
        assert_eq!(judge(&quiet, &big).problems.len(), 1, "230 MB");
        let leak: Vec<_> = (0..=30)
            .map(|m| at(f64::from(m), 0.0, 100.0 + 1.5 * f64::from(m)))
            .collect();
        assert_eq!(judge(&quiet, &leak).problems.len(), 1, "1.5 MB a minute");
    }

    #[test]
    fn minutes_default_to_30() {
        assert_eq!(parse_minutes(&[]), Ok(30));
        assert_eq!(parse_minutes(&["--minutes".into(), "45".into()]), Ok(45));
        assert!(
            parse_minutes(&["--minutes".into(), "3".into()]).is_err(),
            "less than the warm-up"
        );
        assert!(parse_minutes(&["45".into()]).is_err());
    }
}
