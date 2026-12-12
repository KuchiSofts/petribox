//! CPU and memory numbers from `/proc`.

/// Percent of all CPUs busy between two `/proc/stat` samples.
pub fn parse_cpu(prev: &str, now: &str) -> f32 {
    let (Some((busy_a, total_a)), Some((busy_b, total_b))) = (cpu_line(prev), cpu_line(now)) else {
        return 0.0;
    };
    let total = total_b.saturating_sub(total_a);
    if total == 0 {
        return 0.0;
    }
    (busy_b.saturating_sub(busy_a) as f64 * 100.0 / total as f64) as f32
}

/// (busy, total) jiffies from the first "cpu " line. Idle and iowait count
/// as idle; guest time is already inside user time.
fn cpu_line(text: &str) -> Option<(u64, u64)> {
    let line = text.lines().find(|l| l.starts_with("cpu "))?;
    let n: Vec<u64> = line
        .split_whitespace()
        .skip(1)
        .take(8)
        .map(|v| v.parse().unwrap_or(0))
        .collect();
    if n.len() < 4 {
        return None;
    }
    let total: u64 = n.iter().sum();
    let idle = n[3] + n.get(4).copied().unwrap_or(0);
    Some((total - idle, total))
}

/// (used, total) in KiB from `/proc/meminfo`: used is total minus available.
/// The CPU time a process has used, user plus system, in clock ticks,
/// from `/proc/<pid>/stat`. The name field can hold anything, so fields
/// are counted from its last `)`.
pub fn proc_cpu_ticks(stat: &str) -> Option<u64> {
    let after_name = &stat[stat.rfind(')')? + 1..];
    let mut fields = after_name.split_whitespace();
    // After the name: state is field 3, utime field 14, stime field 15.
    let utime: u64 = fields.nth(11)?.parse().ok()?;
    let stime: u64 = fields.next()?.parse().ok()?;
    Some(utime + stime)
}

/// The kernel's clock ticks per second on every Linux the guest runs.
const TICKS_PER_SECOND: f32 = 100.0;

/// CPU use between two tick counts `seconds` apart, as a percent of one CPU.
pub fn proc_cpu_percent(before: u64, after: u64, seconds: f32) -> f32 {
    if seconds <= 0.0 {
        return 0.0;
    }
    after.saturating_sub(before) as f32 / TICKS_PER_SECOND / seconds * 100.0
}

/// Total idle, kernel and user time of all CPUs on Windows, in 100 ns
/// units, as `GetSystemTimes` gives them. Kernel time includes idle time.
#[derive(Clone, Copy, Debug)]
pub struct SystemTimes {
    pub idle: u64,
    pub kernel: u64,
    pub user: u64,
}

/// Percent of all CPUs busy between two Windows samples.
pub fn windows_cpu_percent(before: SystemTimes, after: SystemTimes) -> f32 {
    let idle = after.idle.saturating_sub(before.idle);
    let total = after.kernel.saturating_sub(before.kernel) + after.user.saturating_sub(before.user);
    if total == 0 {
        return 0.0;
    }
    (total.saturating_sub(idle) as f64 * 100.0 / total as f64) as f32
}

/// Percent of one CPU a Windows process used: `before` and `after` are its
/// kernel plus user time in 100 ns units, `seconds` apart.
pub fn windows_proc_cpu_percent(before: u64, after: u64, seconds: f32) -> f32 {
    if seconds <= 0.0 {
        return 0.0;
    }
    after.saturating_sub(before) as f32 / 10_000_000.0 / seconds * 100.0
}

/// Resident memory in KiB from `/proc/<pid>/status`. A process that has
/// ended but not been reaped has no `VmRSS` line.
pub fn proc_rss_kb(status: &str) -> Option<u64> {
    let line = status.lines().find(|l| l.starts_with("VmRSS:"))?;
    line.split_whitespace().nth(1)?.parse().ok()
}

pub fn parse_meminfo(text: &str) -> (u64, u64) {
    let field = |name: &str| {
        text.lines()
            .find_map(|l| l.strip_prefix(name)?.strip_prefix(':'))
            .and_then(|v| v.split_whitespace().next()?.parse::<u64>().ok())
    };
    match (field("MemTotal"), field("MemAvailable")) {
        (Some(total), Some(available)) => (total.saturating_sub(available), total),
        _ => (0, 0),
    }
}

/// The line a Windows image build's measuring start sends on the agent
/// port once the desktop has settled: memory in use, in KiB.
pub fn idle_line(used_kb: u64) -> String {
    format!("IDLE used_kb={used_kb}\n")
}

#[cfg(test)]
mod tests {

    #[test]
    fn the_idle_line_is_what_the_image_build_reads() {
        // petribox-engine-qemu's `ready::parse_idle` reads exactly this.
        assert_eq!(idle_line(1_234_567), "IDLE used_kb=1234567\n");
    }

    use super::*;

    #[test]
    fn windows_cpu_counts_kernel_time_without_idle() {
        // Kernel time on Windows includes idle time.
        let before = SystemTimes {
            idle: 1000,
            kernel: 1500,
            user: 500,
        };
        // 400 more of each kind of time on 1 CPU's worth: 100 idle, 300
        // kernel of which 100 idle, 200 user, so 400 busy out of 500.
        let after = SystemTimes {
            idle: 1100,
            kernel: 1800,
            user: 700,
        };
        assert_eq!(windows_cpu_percent(before, after), 80.0);
        assert_eq!(windows_cpu_percent(after, after), 0.0);
        // Counters that go backwards give 0, not a panic.
        assert_eq!(windows_cpu_percent(after, before), 0.0);
    }

    #[test]
    fn windows_process_cpu_is_in_100_ns_units() {
        // 0.1 s of CPU in 0.2 s is half a core.
        assert_eq!(windows_proc_cpu_percent(0, 1_000_000, 0.2), 50.0);
        assert_eq!(windows_proc_cpu_percent(5, 1, 0.2), 0.0);
        assert_eq!(windows_proc_cpu_percent(0, 1, 0.0), 0.0);
    }

    #[test]
    fn a_process_cpu_time_is_read_past_a_name_with_spaces() {
        // Field 2 is the name in parentheses and may hold spaces and ")".
        let stat = "4242 (my app) x) S 1 4242 4242 0 -1 4194560 100 0 0 0 250 50 0 0 20 0 1 0 1000 1234567 300";
        assert_eq!(proc_cpu_ticks(stat), Some(300));
        assert_eq!(proc_cpu_ticks("garbage"), None);
    }

    #[test]
    fn process_cpu_percent_is_of_one_cpu() {
        // 100 ticks a second: 150 ticks in one second is 1.5 CPUs.
        assert_eq!(proc_cpu_percent(1000, 1150, 1.0), 150.0);
        assert_eq!(proc_cpu_percent(1000, 900, 1.0), 0.0);
        assert_eq!(proc_cpu_percent(0, 10, 0.0), 0.0);
    }

    #[test]
    fn resident_memory_comes_from_status() {
        let status = "Name:\tapp\nVmPeak:\t  9000 kB\nVmRSS:\t  2048 kB\nThreads:\t3\n";
        assert_eq!(proc_rss_kb(status), Some(2048));
        assert_eq!(proc_rss_kb("Name:\tzombie\n"), None);
    }

    #[test]
    fn cpu_percent_from_two_samples() {
        let a = "cpu  100 0 100 800 0 0 0 0 0 0\ncpu0 50 0 50 400 0 0 0 0 0 0\nintr 1\n";
        let b = "cpu  150 0 150 900 0 0 0 0 0 0\ncpu0 75 0 75 450 0 0 0 0 0 0\nintr 2\n";
        assert!((parse_cpu(a, b) - 50.0).abs() < 0.01, "{}", parse_cpu(a, b));
        assert_eq!(parse_cpu(a, a), 0.0);
        assert_eq!(parse_cpu("garbage", b), 0.0);
    }

    #[test]
    fn iowait_counts_as_idle() {
        let a = "cpu  0 0 0 0 0 0 0 0 0 0\n";
        let b = "cpu  10 0 0 50 40 0 0 0 0 0\n";
        assert!((parse_cpu(a, b) - 10.0).abs() < 0.01);
    }

    #[test]
    fn memory_used_is_total_minus_available() {
        let text = "MemTotal:        4005432 kB\nMemFree:          100000 kB\nMemAvailable:    3393088 kB\nBuffers: 1 kB\n";
        assert_eq!(parse_meminfo(text), (612_344, 4_005_432));
        assert_eq!(parse_meminfo("nonsense"), (0, 0));
    }
}
