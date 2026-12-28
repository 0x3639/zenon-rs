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

use zenon_common::panics::recover_blocking;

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

/// The answer of a query that is made once, by one caller.
struct HostInfoCell {
    info: OnceLock<HostInfo>,
    querying: tokio::sync::Mutex<()>,
}

impl HostInfoCell {
    const fn new() -> Self {
        Self {
            info: OnceLock::new(),
            querying: tokio::sync::Mutex::const_new(()),
        }
    }
}

static HOST_INFO: HostInfoCell = HostInfoCell::new();

/// Static host information, queried on first use (synchronously: call it from start-up or
/// blocking code; async callers use [`host_info_async`]).
pub fn host_info() -> &'static HostInfo {
    HOST_INFO.info.get_or_init(query_host_info)
}

/// [`host_info`] for async callers: the one-time query runs on Tokio's blocking pool.
pub async fn host_info_async() -> &'static HostInfo {
    host_info_async_with(&HOST_INFO, query_host_info).await
}

/// [`host_info_async`] over an explicit cell and query (tests inject a recording query). However
/// many callers there are before the first answer, the query takes one thread: that has the guard,
/// so it does not matter whether the caller still waits.
async fn host_info_async_with(
    cell: &'static HostInfoCell,
    query: fn() -> HostInfo,
) -> &'static HostInfo {
    if let Some(info) = cell.info.get() {
        return info;
    }
    let querying = cell.querying.lock().await;
    if let Some(info) = cell.info.get() {
        return info;
    }
    let ask = move || {
        let _querying = querying;
        cell.info.get_or_init(query)
    };
    match recover_blocking(ask).await {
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
/// Callers serialize on an async mutex: the first caller after expiry hands the mutex guard to a
/// detached refresh task (`tokio::spawn` wrapping `spawn_blocking(query)`) and waits for it,
/// while the others wait for (and then reuse) its sample. Because the detached task owns the
/// guard and stores the sample itself, a caller that is cancelled mid-refresh (an RPC client
/// that disconnects) never loses the sample or causes a second refresh in the same window.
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

    pub(crate) async fn get(&'static self) -> u64 {
        let mut slot = self.slot.lock().await;
        if let Some((sampled_at, value)) = *slot {
            if sampled_at.elapsed() < self.ttl {
                return value;
            }
        }
        self.refreshes.fetch_add(1, Ordering::Relaxed);
        let refresh = tokio::spawn(async move {
            let sampled = recover_blocking(self.query).await;
            if let Ok(value) = sampled {
                *slot = Some((Instant::now(), value));
            }
            sampled
        });
        match refresh.await {
            Ok(Ok(value)) => value,
            Ok(Err(join)) | Err(join) => std::panic::resume_unwind(join.into_panic()),
        }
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
    use zenon_common::panics::Recover;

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

    /// Whether this Linux host's `/etc/os-release` carries `VERSION_ID` (rolling releases such
    /// as Arch Linux omit it, and gopsutil then reports an empty `platformVersion`).
    fn linux_os_release_has_version_id() -> bool {
        std::fs::read_to_string("/etc/os-release")
            .ok()
            .and_then(|rel| os_release_field(&rel, "VERSION_ID"))
            .is_some_and(|v| !v.is_empty())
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
            let version_expected = go_os() == "darwin" || linux_os_release_has_version_id();
            assert_eq!(
                !info.platform_version.is_empty(),
                version_expected,
                "{info:?}"
            );
            let free = memory_free().await;
            assert!(free > 0 && free <= info.memory_total, "{free} of {info:?}");
        }
    }

    /// An `/etc/os-release` without `VERSION_ID` (Arch Linux) yields an empty platform version
    /// rather than an error, like gopsutil.
    #[test]
    fn os_release_without_version_id_yields_empty_version() {
        let arch = "NAME=\"Arch Linux\"\nPRETTY_NAME=\"Arch Linux\"\nID=arch\nBUILD_ID=rolling\n";
        assert_eq!(os_release_field(arch, "ID").as_deref(), Some("arch"));
        assert_eq!(os_release_field(arch, "VERSION_ID"), None);
        assert_eq!(linux_family("arch", ""), "arch");
    }

    static SAMPLER_THREADS: std::sync::Mutex<Vec<std::thread::ThreadId>> =
        std::sync::Mutex::new(Vec::new());

    fn recording_memory_query() -> u64 {
        SAMPLER_THREADS
            .lock()
            .unwrap()
            .push(std::thread::current().id());
        7
    }

    fn recording_host_query() -> HostInfo {
        SAMPLER_THREADS
            .lock()
            .unwrap()
            .push(std::thread::current().id());
        HostInfo {
            os: "test".to_owned(),
            ..HostInfo::default()
        }
    }

    /// The blocking samplers behind `memoryFree` and `host_info_async` never run on a Tokio
    /// worker: on a `current_thread` runtime the only worker is the test thread, and both
    /// samplers must have run on another (blocking-pool) thread.
    #[tokio::test(flavor = "current_thread")]
    async fn samplers_never_run_on_a_tokio_worker_thread() {
        static CACHE: SampleCache =
            SampleCache::new(Duration::from_secs(60), recording_memory_query);
        static INFO: HostInfoCell = HostInfoCell::new();
        let worker = std::thread::current().id();
        assert_eq!(CACHE.get().await, 7);
        assert_eq!(
            host_info_async_with(&INFO, recording_host_query).await.os,
            "test"
        );
        let threads = SAMPLER_THREADS.lock().unwrap().clone();
        assert_eq!(threads.len(), 2, "each sampler runs exactly once");
        for t in threads {
            assert_ne!(
                t, worker,
                "a blocking sampler ran on the Tokio worker thread"
            );
        }
        // Cached afterwards: no further sampling.
        assert_eq!(CACHE.get().await, 7);
        assert_eq!(
            host_info_async_with(&INFO, recording_host_query).await.os,
            "test"
        );
        assert_eq!(SAMPLER_THREADS.lock().unwrap().len(), 2);
    }

    static HOST_QUERIES: AtomicUsize = AtomicUsize::new(0);
    static HOST_MAY_ANSWER: std::sync::Barrier = std::sync::Barrier::new(2);

    fn slow_host_query() -> HostInfo {
        HOST_QUERIES.fetch_add(1, Ordering::SeqCst);
        HOST_MAY_ANSWER.wait();
        HostInfo::default()
    }

    /// Callers that come while the host is asked, or have gone, take no further thread.
    #[test]
    fn the_host_is_asked_on_one_thread_only() {
        static INFO: HostInfoCell = HostInfoCell::new();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .max_blocking_threads(2)
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let ask = || tokio::spawn(host_info_async_with(&INFO, slow_host_query));
            let gone = ask();
            while HOST_QUERIES.load(Ordering::SeqCst) == 0 {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
            gone.abort();
            let callers: Vec<_> = (0..50).map(|_| ask()).collect();
            tokio::task::yield_now().await;
            let second_thread = tokio::task::spawn_blocking(|| ());
            let free = tokio::time::timeout(Duration::from_secs(5), second_thread).await;
            HOST_MAY_ANSWER.wait();
            assert!(free.is_ok(), "the callers have taken the second thread");
            for caller in callers {
                caller.await.unwrap();
            }
        });
        assert_eq!(HOST_QUERIES.load(Ordering::SeqCst), 1);
    }

    static SLOW_QUERIES: AtomicUsize = AtomicUsize::new(0);

    fn slow_counting_query() -> u64 {
        SLOW_QUERIES.fetch_add(1, Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(60));
        99
    }

    /// Many callers cancelled while the refresh is in flight cause at most ONE refresh per TTL
    /// window, and the refreshed sample is cached for the next caller (no sample loss).
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn cancelled_callers_never_lose_the_sample_or_refresh_twice() {
        static CACHE: SampleCache = SampleCache::new(Duration::from_secs(30), slow_counting_query);
        let cancelled: Vec<_> = (0..200)
            .map(|_| {
                tokio::spawn(async {
                    tokio::time::timeout(Duration::from_millis(5), CACHE.get()).await
                })
            })
            .collect();
        for c in cancelled {
            assert!(c.await.unwrap().is_err(), "caller must have been cancelled");
        }
        // Every caller gave up; the detached refresh still completes and stores its sample.
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while CACHE.slot.try_lock().map_or(true, |s| s.is_none()) {
            assert!(std::time::Instant::now() < deadline, "sample never stored");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(SLOW_QUERIES.load(Ordering::SeqCst), 1);
        assert_eq!(CACHE.refreshes(), 1);
        let started = std::time::Instant::now();
        assert_eq!(CACHE.get().await, 99);
        assert!(
            started.elapsed() < Duration::from_millis(50),
            "served from cache"
        );
        assert_eq!(SLOW_QUERIES.load(Ordering::SeqCst), 1);
        assert_eq!(CACHE.refreshes(), 1);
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

    /// Both queries are part of a call, which recovers what panics in them. The hook belongs to the
    /// whole process, so this is another one.
    #[test]
    fn a_query_that_panics_does_not_end_the_node() {
        static CACHE: SampleCache = SampleCache::new(Duration::ZERO, || panic!("no sample"));
        static INFO: HostInfoCell = HostInfoCell::new();
        const CHILD: &str = "ZENON_TEST_OS_INFO_PANICS";
        if std::env::var_os(CHILD).is_none() {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            let name = "os_info::tests::a_query_that_panics_does_not_end_the_node";
            let out = child.args(["--exact", name]).env(CHILD, "1").output();
            let out = out.unwrap();
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(out.status.success(), "{}\n{stderr}", out.status);
            return;
        }
        zenon_common::logs::log_panics(|_, write| {
            write(true);
            std::process::exit(42)
        });
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(async {
            // The panic of the first caller leaves the query to the second one.
            for _ in 0..2 {
                assert!(Recover(Box::pin(CACHE.get())).await.is_err());
                let info = host_info_async_with(&INFO, || panic!("no host"));
                assert!(Recover(Box::pin(info)).await.is_err());
            }
        });
    }
}
