//! Platform host information for `stats.osInfo` and the default WebSocket origin
//! (`docs/ARCHITECTURE_UPGRADE_PLAN.md` §3.3.10), replacing `sysinfo` with zero `unsafe`.
//!
//! Mirrors gopsutil `host.Info()` / `mem.VirtualMemory()` field semantics used by Go
//! `rpc/api/stats.go`:
//! - Linux: `/etc/os-release` (`ID`, `ID_LIKE`, `VERSION_ID`), `/proc/sys/kernel/osrelease`,
//!   `/proc/meminfo` (`MemTotal`, `MemAvailable`), `/proc/sys/kernel/hostname`.
//! - macOS: the absolute system binaries `/usr/sbin/sysctl -n <name>` (`kern.osproductversion`,
//!   falling back to `/usr/bin/sw_vers -productVersion`; `kern.osrelease`, `hw.memsize`,
//!   `kern.hostname`) and `/usr/bin/vm_stat` (available = (free + inactive) pages, as gopsutil
//!   computes it). No executable is ever resolved through `PATH`.
//! - Elsewhere (Windows included) `os` is set and the other static fields stay empty, memory
//!   is reported as `0`: the crate forbids `unsafe`, so the Win32 memory/version calls are
//!   not made (plan §3.3.10).
//!
//! Cost model: the static facts (`HostInfo`, including the CPU count) are queried once per
//! process. `memoryFree` is the only dynamic field; [`memory_free`] serves it from a
//! [`MEMORY_FREE_TTL`] (1 s) cache refreshed single-flight on Tokio's blocking pool, so a burst
//! of `stats.osInfo` calls costs at most one query per second and never runs a subprocess or
//! file read on an async worker.
//!
//! Failures leave fields at zero values, matching Go (`OsInfo` never returns an error).

use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

/// macOS `sysctl(8)`.
const SYSCTL: &str = "/usr/sbin/sysctl";
/// macOS `vm_stat(1)`.
const VM_STAT: &str = "/usr/bin/vm_stat";
/// macOS `sw_vers(1)`.
const SW_VERS: &str = "/usr/bin/sw_vers";

/// Freshness bound of the cached `memoryFree` sample.
pub const MEMORY_FREE_TTL: Duration = Duration::from_secs(1);

/// Static host facts (queried once per process).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HostInfo {
    /// Go `runtime.GOOS` spelling (`darwin`, `linux`, `windows`, ...).
    pub os: String,
    pub platform: String,
    pub platform_family: String,
    pub platform_version: String,
    pub kernel_version: String,
    pub memory_total: u64,
    /// Logical CPUs (Go `runtime.NumCPU`).
    pub num_cpu: usize,
}

/// Maps Rust's `std::env::consts::OS` to Go's `runtime.GOOS`.
#[must_use]
pub fn go_os() -> &'static str {
    match std::env::consts::OS {
        "macos" => "darwin",
        other => other,
    }
}

/// Runs the system binary at the absolute path `cmd` (never a `PATH` lookup).
fn run(cmd: &str, args: &[&str]) -> Option<String> {
    debug_assert!(cmd.starts_with('/'), "{cmd} must be absolute");
    let out = Command::new(cmd).args(args).output().ok()?;
    if !out.status.success() {
        return None;
    }
    String::from_utf8(out.stdout).ok()
}

fn sysctl(name: &str) -> Option<String> {
    run(SYSCTL, &["-n", name])
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

fn read_trimmed(path: &str) -> Option<String> {
    std::fs::read_to_string(path)
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

/// Parses `/etc/os-release` `KEY=value` pairs (values may be quoted).
fn os_release_field(contents: &str, key: &str) -> Option<String> {
    contents.lines().find_map(|line| {
        let (k, v) = line.split_once('=')?;
        (k.trim() == key).then(|| v.trim().trim_matches('"').trim_matches('\'').to_owned())
    })
}

/// gopsutil `getPlatformFamily` mapping for Linux distribution IDs.
fn linux_family(id: &str, id_like: &str) -> String {
    let fam = match id {
        "debian" | "ubuntu" | "linuxmint" | "raspbian" | "pop" => "debian",
        "fedora" => "fedora",
        "oracle"
        | "centos"
        | "redhat"
        | "rhel"
        | "scientific"
        | "enterpriseenterprise"
        | "amazon"
        | "xenserver"
        | "cloudlinux"
        | "ibm_powerkvm"
        | "almalinux"
        | "rocky" => "rhel",
        "suse" | "opensuse" | "opensuse-leap" | "opensuse-tumbleweed" | "sles" => "suse",
        "gentoo" => "gentoo",
        "slackware" => "slackware",
        "arch" | "manjaro" => "arch",
        "exherbo" => "exherbo",
        "alpine" => "alpine",
        "coreos" => "coreos",
        "solus" => "solus",
        "neokylin" => "neokylin",
        "anolis" => "anolis",
        _ => "",
    };
    if fam.is_empty() {
        id_like.split_whitespace().next().unwrap_or("").to_owned()
    } else {
        fam.to_owned()
    }
}

/// Parses a `/proc/meminfo` `Key:   N kB` line into bytes.
fn meminfo_bytes(contents: &str, key: &str) -> Option<u64> {
    contents.lines().find_map(|line| {
        let rest = line.strip_prefix(key)?.strip_prefix(':')?;
        let kb: u64 = rest.split_whitespace().next()?.parse().ok()?;
        Some(kb.saturating_mul(1024))
    })
}

/// Parses `vm_stat` output into `(free + inactive) * page_size` bytes.
fn vm_stat_available(out: &str) -> Option<u64> {
    let page_size: u64 = out
        .lines()
        .next()?
        .split("page size of ")
        .nth(1)?
        .split_whitespace()
        .next()?
        .parse()
        .ok()?;
    let pages = |key: &str| -> Option<u64> {
        out.lines().find_map(|l| {
            l.strip_prefix(key)?
                .trim()
                .trim_end_matches('.')
                .parse::<u64>()
                .ok()
        })
    };
    Some(
        pages("Pages free:")?
            .saturating_add(pages("Pages inactive:")?)
            .saturating_mul(page_size),
    )
}

fn query_host_info() -> HostInfo {
    let mut info = HostInfo {
        os: go_os().to_owned(),
        num_cpu: std::thread::available_parallelism()
            .map(usize::from)
            .unwrap_or(1),
        ..HostInfo::default()
    };
    match go_os() {
        "linux" => {
            if let Ok(rel) = std::fs::read_to_string("/etc/os-release") {
                let id = os_release_field(&rel, "ID").unwrap_or_default();
                let id_like = os_release_field(&rel, "ID_LIKE").unwrap_or_default();
                info.platform_family = linux_family(&id, &id_like);
                info.platform = id;
                info.platform_version = os_release_field(&rel, "VERSION_ID").unwrap_or_default();
            }
            info.kernel_version = read_trimmed("/proc/sys/kernel/osrelease").unwrap_or_default();
            if let Ok(mem) = std::fs::read_to_string("/proc/meminfo") {
                info.memory_total = meminfo_bytes(&mem, "MemTotal").unwrap_or(0);
            }
        }
        "darwin" => {
            info.platform = "darwin".to_owned();
            info.platform_family = "Standalone Workstation".to_owned();
            info.platform_version = sysctl("kern.osproductversion")
                .or_else(|| {
                    run(SW_VERS, &["-productVersion"])
                        .map(|s| s.trim().to_owned())
                        .filter(|s| !s.is_empty())
                })
                .unwrap_or_default();
            info.kernel_version = sysctl("kern.osrelease").unwrap_or_default();
            info.memory_total = sysctl("hw.memsize")
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
        }
        _ => {}
    }
    info
}

static HOST_INFO: OnceLock<HostInfo> = OnceLock::new();

/// Static host information, queried on first use (synchronously: call it from start-up or
/// blocking code; async callers use [`host_info_async`]).
pub fn host_info() -> &'static HostInfo {
    HOST_INFO.get_or_init(query_host_info)
}

/// [`host_info`] for async callers: the one-time query runs on Tokio's blocking pool.
pub async fn host_info_async() -> &'static HostInfo {
    if let Some(info) = HOST_INFO.get() {
        return info;
    }
    match tokio::task::spawn_blocking(host_info).await {
        Ok(info) => info,
        Err(join) => std::panic::resume_unwind(join.into_panic()),
    }
}

/// Currently available memory in bytes, queried directly (`0` when unknown).
fn query_memory_available() -> u64 {
    match go_os() {
        "linux" => std::fs::read_to_string("/proc/meminfo")
            .ok()
            .and_then(|m| meminfo_bytes(&m, "MemAvailable"))
            .unwrap_or(0),
        "darwin" => run(VM_STAT, &[])
            .and_then(|out| vm_stat_available(&out))
            .unwrap_or(0),
        _ => 0,
    }
}

/// A sampled value refreshed at most once per `ttl`, single-flight, on Tokio's blocking pool.
///
/// Callers serialize on an async mutex: the first caller after expiry runs `query` with
/// `spawn_blocking` while the others wait for (and then reuse) its sample.
pub(crate) struct SampleCache {
    ttl: Duration,
    query: fn() -> u64,
    slot: tokio::sync::Mutex<Option<(Instant, u64)>>,
    refreshes: AtomicUsize,
}

impl SampleCache {
    pub(crate) const fn new(ttl: Duration, query: fn() -> u64) -> Self {
        Self {
            ttl,
            query,
            slot: tokio::sync::Mutex::const_new(None),
            refreshes: AtomicUsize::new(0),
        }
    }

    pub(crate) async fn get(&self) -> u64 {
        let mut slot = self.slot.lock().await;
        if let Some((sampled_at, value)) = *slot {
            if sampled_at.elapsed() < self.ttl {
                return value;
            }
        }
        self.refreshes.fetch_add(1, Ordering::Relaxed);
        let value = match tokio::task::spawn_blocking(self.query).await {
            Ok(value) => value,
            Err(join) => std::panic::resume_unwind(join.into_panic()),
        };
        *slot = Some((Instant::now(), value));
        value
    }

    /// Number of samples taken so far.
    #[cfg(test)]
    pub(crate) fn refreshes(&self) -> usize {
        self.refreshes.load(Ordering::Relaxed)
    }
}

pub(crate) static MEMORY_FREE: SampleCache =
    SampleCache::new(MEMORY_FREE_TTL, query_memory_available);

/// Available memory in bytes (gopsutil `VirtualMemory().Available`), at most
/// [`MEMORY_FREE_TTL`] old.
pub async fn memory_free() -> u64 {
    MEMORY_FREE.get().await
}

/// The machine's host name (Go `os.Hostname`), cached after the first call.
pub fn host_name() -> Option<String> {
    static NAME: OnceLock<Option<String>> = OnceLock::new();
    NAME.get_or_init(|| {
        let from_os = match go_os() {
            "linux" => read_trimmed("/proc/sys/kernel/hostname"),
            "darwin" => sysctl("kern.hostname"),
            _ => None,
        };
        from_os
            .or_else(|| std::env::var("HOSTNAME").ok().filter(|h| !h.is_empty()))
            .or_else(|| std::env::var("COMPUTERNAME").ok().filter(|h| !h.is_empty()))
    })
    .clone()
}

/// Number of logical CPUs (Go `runtime.NumCPU`), cached with the static host facts.
#[must_use]
pub fn num_cpu() -> usize {
    host_info().num_cpu
}

/// Live task count of the current Tokio runtime (the analogue of Go `runtime.NumGoroutine`),
/// or `1` outside a runtime.
#[must_use]
pub fn num_tasks() -> usize {
    tokio::runtime::Handle::try_current()
        .map(|h| h.metrics().num_alive_tasks().max(1))
        .unwrap_or(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parsers_handle_reference_outputs() {
        let rel = "NAME=\"Ubuntu\"\nID=ubuntu\nID_LIKE=debian\nVERSION_ID=\"22.04\"\n";
        assert_eq!(os_release_field(rel, "ID").as_deref(), Some("ubuntu"));
        assert_eq!(
            os_release_field(rel, "VERSION_ID").as_deref(),
            Some("22.04")
        );
        assert_eq!(linux_family("ubuntu", "debian"), "debian");
        assert_eq!(linux_family("rocky", ""), "rhel");
        assert_eq!(linux_family("mystery", "arch foo"), "arch");

        let mem = "MemTotal:       16314180 kB\nMemFree:  1 kB\nMemAvailable:   12000000 kB\n";
        assert_eq!(meminfo_bytes(mem, "MemTotal"), Some(16_314_180 * 1024));
        assert_eq!(meminfo_bytes(mem, "MemAvailable"), Some(12_000_000 * 1024));
        assert_eq!(meminfo_bytes(mem, "Mem"), None);

        let vm = "Mach Virtual Memory Statistics: (page size of 16384 bytes)\nPages free:                                    79793.\nPages active:                                1191721.\nPages inactive:                              1180447.\n";
        assert_eq!(vm_stat_available(vm), Some((79_793 + 1_180_447) * 16_384));
    }

    /// macOS system binaries are spawned by absolute path, never resolved through `PATH`.
    #[test]
    fn system_binaries_are_absolute_paths() {
        assert_eq!(SYSCTL, "/usr/sbin/sysctl");
        assert_eq!(VM_STAT, "/usr/bin/vm_stat");
        assert_eq!(SW_VERS, "/usr/bin/sw_vers");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn live_host_info_is_populated_on_supported_platforms() {
        let info = host_info_async().await;
        assert_eq!(info.os, go_os());
        assert!(info.num_cpu >= 1);
        assert_eq!(num_cpu(), info.num_cpu);
        if matches!(go_os(), "linux" | "darwin") {
            assert!(info.memory_total > 0, "{info:?}");
            assert!(!info.kernel_version.is_empty(), "{info:?}");
            assert!(!info.platform_version.is_empty(), "{info:?}");
            let free = memory_free().await;
            assert!(free > 0 && free <= info.memory_total, "{free} of {info:?}");
        }
    }

    static QUERIES: AtomicUsize = AtomicUsize::new(0);

    fn counting_query() -> u64 {
        QUERIES.fetch_add(1, Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(20));
        42
    }

    /// 256 concurrent readers within one TTL share ONE blocking query; after the TTL the next
    /// reader refreshes once more.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn sample_cache_is_single_flight_and_ttl_bounded() {
        static CACHE: SampleCache = SampleCache::new(Duration::from_millis(400), counting_query);
        let readers: Vec<_> = (0..256)
            .map(|_| tokio::spawn(async { CACHE.get().await }))
            .collect();
        for r in readers {
            assert_eq!(r.await.unwrap(), 42);
        }
        assert_eq!(QUERIES.load(Ordering::SeqCst), 1);
        assert_eq!(CACHE.refreshes(), 1);
        tokio::time::sleep(Duration::from_millis(450)).await;
        assert_eq!(CACHE.get().await, 42);
        assert_eq!(QUERIES.load(Ordering::SeqCst), 2);
        assert_eq!(CACHE.refreshes(), 2);
    }
}
