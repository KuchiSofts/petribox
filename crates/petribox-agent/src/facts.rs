//! What the agent reports about the guest when it says hello.
use crate::stats::parse_meminfo;
use petribox_proto::AgentFacts;

pub fn from_proc(cpuinfo: &str, meminfo: &str, nics: u32) -> AgentFacts {
    let value = |line: &str| line.split_once(':').map(|(_, v)| v.trim().to_string());
    let cpus = cpuinfo
        .lines()
        .filter(|l| l.starts_with("processor"))
        .count() as u32;
    let cpu_name = cpuinfo
        .lines()
        .find(|l| l.starts_with("model name"))
        .and_then(value)
        .unwrap_or_default();
    let (used_kb, mem_kb) = parse_meminfo(meminfo);
    AgentFacts {
        cpus,
        mem_kb,
        used_kb,
        nics,
        cpu_name,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_cpu_name_comes_from_model_name() {
        let cpuinfo = "processor\t: 0\nmodel name\t: Intel(R) Core(TM) i5-8250U CPU @ 1.60GHz\n\nprocessor\t: 1\nmodel name\t: Intel(R) Core(TM) i5-8250U CPU @ 1.60GHz\n";
        let meminfo = "MemTotal: 4005432 kB\nMemAvailable: 3393088 kB\n";
        let f = from_proc(cpuinfo, meminfo, 1);
        assert_eq!(f.cpus, 2);
        assert_eq!(f.cpu_name, "Intel(R) Core(TM) i5-8250U CPU @ 1.60GHz");
        assert_eq!((f.mem_kb, f.used_kb, f.nics), (4_005_432, 612_344, 1));
    }
}
