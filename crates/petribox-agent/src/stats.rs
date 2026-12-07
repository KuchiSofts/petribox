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

#[cfg(test)]
mod tests {
    use super::*;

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
