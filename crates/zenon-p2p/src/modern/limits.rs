//! How go-libp2p, and so go-zenon-v1, sizes its limits: most of them grow with the memory of the
//! machine (`p2p/host/resource-manager/limit_config_default.go`, `ScalingLimitConfig.AutoScale`).

/// One limit of `rcmgr.DefaultLimits`.
#[derive(Clone, Copy)]
pub(super) struct Limit {
    /// What a machine with hardly any memory gets.
    base: usize,
    /// What each GiB of memory for libp2p adds.
    per_gib: usize,
}

impl Limit {
    pub(super) const fn new(base: usize, per_gib: usize) -> Self {
        Self { base, per_gib }
    }

    pub(super) const fn with(self, memory_mib: usize) -> usize {
        self.base + ((self.per_gib * memory_mib) >> 10)
    }
}

/// The memory limits are sized for when this machine's is not known: that of 16 GiB.
const DEFAULT_MEMORY_MIB: usize = 2048;

/// The memory go-libp2p sizes its limits for, in MiB: an eighth of the machine's.
pub(super) fn memory_mib() -> usize {
    // Only Linux says without an `unsafe` call. This is the value go-libp2p gets there.
    std::fs::read_to_string("/proc/meminfo")
        .ok()
        .and_then(|info| meminfo_mib(&info))
        .unwrap_or(DEFAULT_MEMORY_MIB)
}

fn meminfo_mib(info: &str) -> Option<usize> {
    let total = info.lines().find_map(|l| l.strip_prefix("MemTotal:"))?;
    let kib: usize = total.trim().strip_suffix("kB")?.trim().parse().ok()?;
    // An eighth of up to 128 MiB counts as none.
    Some(if kib > 1 << 20 { kib >> 13 } else { 0 })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_memory_is_an_eighth_of_the_machines() {
        let of = |kib: usize| meminfo_mib(&format!("MemTotal:  {kib} kB\nMemFree:  1 kB\n"));
        assert_eq!(of(16 << 20), Some(2048));
        assert_eq!(of(15_990_172), Some(1951));
        assert_eq!(of((1 << 20) + 1), Some(128));
        assert_eq!(of(1 << 20), Some(0));
        assert_eq!(meminfo_mib("MemFree: 1 kB\n"), None);
        assert_eq!(meminfo_mib("MemTotal: many kB\n"), None);
    }
}
