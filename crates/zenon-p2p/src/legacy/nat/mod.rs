//! Network port mapping mechanisms (`p2p/legacy/nat/nat.go`).

pub mod natpmp;
pub mod natupnp;

use std::fmt;
use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::Notify;
use tokio::task::JoinHandle;
use zenon_common::cancel::CancellationToken;
use zenon_common::logs::targets;
use zenon_common::sync::Mutex;
use zenon_common::{zdebug, zinfo};

use crate::message::BoxFuture;
use crate::peer_error::P2pError;

pub const MAP_TIMEOUT: Duration = Duration::from_secs(20 * 60);
pub const MAP_UPDATE_INTERVAL: Duration = Duration::from_secs(15 * 60);

/// Mechanism that can map local ports to Internet-accessible ports (`nat.Interface`).
pub trait Nat: Send + Sync + fmt::Display {
    /// Manages a mapping between a local port and an external port.
    /// `protocol` is `"UDP"` or `"TCP"`.
    fn add_mapping(
        &self,
        protocol: &str,
        extport: u16,
        intport: u16,
        name: &str,
        lifetime: Duration,
    ) -> BoxFuture<'_, Result<(), P2pError>>;

    /// Removes a previously added port mapping.
    fn delete_mapping(
        &self,
        protocol: &str,
        extport: u16,
        intport: u16,
    ) -> BoxFuture<'_, Result<(), P2pError>>;

    /// Returns the external (Internet-facing) IP address of the gateway device.
    fn external_ip(&self) -> BoxFuture<'_, Result<IpAddr, P2pError>>;
}

/// Parses a NAT interface description (`nat.Parse`).
///
/// Supported formats (case-insensitive mechanism names):
/// - `""`, `"none"`, `"off"` -> `Ok(None)`
/// - `"any"`, `"auto"`, `"on"` -> `Ok(Some(any()))`
/// - `"extip:<ip>"`, `"ip:<ip>"` -> `Ok(Some(ext_ip(ip)))`
/// - `"upnp"` -> `Ok(Some(upnp()))`
/// - `"pmp"`, `"natpmp"`, `"nat-pmp"` (optional `:<gateway-ip>`) -> `Ok(Some(pmp(gw)))`
pub fn parse(spec: &str) -> Result<Option<Arc<dyn Nat>>, P2pError> {
    let mut parts = spec.splitn(2, ':');
    let raw_mech = parts.next().unwrap_or("");
    let mech = raw_mech.to_ascii_lowercase();
    let ip = match parts.next() {
        Some(ip_str) => {
            let parsed: IpAddr = ip_str
                .parse()
                .map_err(|_| P2pError::other("invalid IP address"))?;
            Some(parsed)
        }
        None => None,
    };

    match mech.as_str() {
        "" | "none" | "off" => Ok(None),
        "any" | "auto" | "on" => Ok(Some(any())),
        "extip" | "ip" => match ip {
            Some(addr) => Ok(Some(ext_ip(addr))),
            None => Err(P2pError::other("missing IP address")),
        },
        "upnp" => Ok(Some(upnp())),
        "pmp" | "natpmp" | "nat-pmp" => Ok(Some(pmp(ip))),
        _ => Err(P2pError::other(format!("unknown mechanism {:?}", raw_mech))),
    }
}

/// Adds a port mapping on `m` and keeps it alive until `cancel` is triggered (`nat.Map`).
///
/// Deletes the mapping before returning.
pub async fn map(
    m: Arc<dyn Nat>,
    cancel: CancellationToken,
    protocol: &str,
    extport: u16,
    intport: u16,
    name: &str,
) {
    if let Err(err) = m
        .add_mapping(protocol, intport, extport, name, MAP_TIMEOUT)
        .await
    {
        zdebug!(
            target: targets::P2P,
            protocol = protocol,
            port = intport,
            error = %err,
            "network port could not be mapped"
        );
    } else {
        zinfo!(
            target: targets::P2P,
            protocol = protocol,
            extport = extport,
            intport = intport,
            name = name,
            nat = %m,
            "mapped network port"
        );
    }

    loop {
        tokio::select! {
            _ = cancel.cancelled() => break,
            _ = tokio::time::sleep(MAP_UPDATE_INTERVAL) => {
                zdebug!(
                    target: targets::P2P,
                    protocol = protocol,
                    extport = extport,
                    intport = intport,
                    name = name,
                    nat = %m,
                    "refresh port mapping"
                );
                if let Err(err) = m
                    .add_mapping(protocol, intport, extport, name, MAP_TIMEOUT)
                    .await
                {
                    zdebug!(
                        target: targets::P2P,
                        protocol = protocol,
                        port = intport,
                        error = %err,
                        "network port could not be mapped"
                    );
                }
            }
        }
    }

    zdebug!(
        target: targets::P2P,
        protocol = protocol,
        extport = extport,
        intport = intport,
        name = name,
        nat = %m,
        "deleting port mapping"
    );
    let _ = m.delete_mapping(protocol, extport, intport).await;
}

/// Assumes the local machine is directly reachable on `ip` (`nat.ExtIP`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExtIp(pub IpAddr);

pub fn ext_ip(ip: IpAddr) -> Arc<dyn Nat> {
    Arc::new(ExtIp(ip))
}

impl fmt::Display for ExtIp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ExtIP({})", self.0)
    }
}

impl Nat for ExtIp {
    fn add_mapping(
        &self,
        _protocol: &str,
        _extport: u16,
        _intport: u16,
        _name: &str,
        _lifetime: Duration,
    ) -> BoxFuture<'_, Result<(), P2pError>> {
        Box::pin(async { Ok(()) })
    }

    fn delete_mapping(
        &self,
        _protocol: &str,
        _extport: u16,
        _intport: u16,
    ) -> BoxFuture<'_, Result<(), P2pError>> {
        Box::pin(async { Ok(()) })
    }

    fn external_ip(&self) -> BoxFuture<'_, Result<IpAddr, P2pError>> {
        let ip = self.0;
        Box::pin(async move { Ok(ip) })
    }
}

/// Returns a port mapper that auto-discovers either UPnP or NAT-PMP (`nat.Any`).
pub fn any() -> Arc<dyn Nat> {
    start_autodisc("UPnP or NAT-PMP", || {
        Box::pin(async {
            let (tx, mut rx) = tokio::sync::mpsc::channel::<Option<Arc<dyn Nat>>>(2);
            let tx1 = tx.clone();
            tokio::spawn(async move {
                let _ = tx1.send(natupnp::discover_upnp().await).await;
            });
            tokio::spawn(async move {
                let _ = tx.send(natpmp::discover_pmp().await).await;
            });
            for _ in 0..2 {
                if let Some(Some(found)) = rx.recv().await {
                    return Some(found);
                }
            }
            None
        })
    })
}

/// Returns a port mapper that discovers UPnP IGD gateways (`nat.UPnP`).
pub fn upnp() -> Arc<dyn Nat> {
    start_autodisc("UPnP", || Box::pin(natupnp::discover_upnp()))
}

/// Returns a NAT-PMP port mapper (`nat.PMP`).
///
/// If `gateway` is `None`, auto-discovers a gateway on the local network.
pub fn pmp(gateway: Option<IpAddr>) -> Arc<dyn Nat> {
    if let Some(gw) = gateway {
        return Arc::new(natpmp::Pmp::new(gw));
    }
    start_autodisc("NAT-PMP", || Box::pin(natpmp::discover_pmp()))
}

type ProbeFn = Box<dyn FnOnce() -> BoxFuture<'static, Option<Arc<dyn Nat>>> + Send + 'static>;

struct AutoDiscState {
    started: bool,
    done: bool,
    found: Option<Arc<dyn Nat>>,
}

/// Lazily auto-discovered NAT wrapper (`OWNERSHIP.tsv` row 32, `nat.autodisc`).
///
/// `mu` is locked ONLY to read/publish the discovered NAT interface and NEVER
/// held across UPnP/NAT-PMP network probes.
pub struct AutoDisc {
    what: String,
    mu: Mutex<AutoDiscState>,
    probe: Mutex<Option<ProbeFn>>,
    notify: Notify,
    task: Mutex<Option<JoinHandle<()>>>,
}

impl AutoDisc {
    fn spawn_probe(self: &Arc<Self>, handle: &tokio::runtime::Handle) {
        let probe = {
            let mut st = self.mu.lock();
            if st.started || st.done {
                return;
            }
            st.started = true;
            self.probe.lock().take()
        };
        let Some(probe) = probe else {
            return;
        };
        let me = Arc::clone(self);
        let jh = handle.spawn(async move {
            let discovered = probe().await;
            {
                let mut st = me.mu.lock();
                st.found = discovered;
                st.done = true;
            }
            me.notify.notify_waiters();
        });
        *self.task.lock() = Some(jh);
    }

    async fn wait(self: &Arc<Self>) -> Result<Arc<dyn Nat>, P2pError> {
        loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();

            let (done, started, found) = {
                let st = self.mu.lock();
                (st.done, st.started, st.found.clone())
            };

            if done {
                return found
                    .ok_or_else(|| P2pError::other(format!("no {} router discovered", self.what)));
            }

            if !started {
                let handle = tokio::runtime::Handle::current();
                self.spawn_probe(&handle);
            }

            notified.await;
        }
    }
}

/// Helper wrapper holding `Arc<AutoDisc>` so trait methods can clone `Arc<AutoDisc>`
/// cleanly while returning `Arc<dyn Nat>`.
struct AutoDiscHandle(Arc<AutoDisc>);

impl fmt::Display for AutoDiscHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let found = self.0.mu.lock().found.clone();
        match found {
            Some(nat) => write!(f, "{nat}"),
            None => f.write_str(&self.0.what),
        }
    }
}

impl Nat for AutoDiscHandle {
    fn add_mapping(
        &self,
        protocol: &str,
        extport: u16,
        intport: u16,
        name: &str,
        lifetime: Duration,
    ) -> BoxFuture<'_, Result<(), P2pError>> {
        let protocol = protocol.to_owned();
        let name = name.to_owned();
        Box::pin(async move {
            let nat = self.0.wait().await?;
            nat.add_mapping(&protocol, extport, intport, &name, lifetime)
                .await
        })
    }

    fn delete_mapping(
        &self,
        protocol: &str,
        extport: u16,
        intport: u16,
    ) -> BoxFuture<'_, Result<(), P2pError>> {
        let protocol = protocol.to_owned();
        Box::pin(async move {
            let nat = self.0.wait().await?;
            nat.delete_mapping(&protocol, extport, intport).await
        })
    }

    fn external_ip(&self) -> BoxFuture<'_, Result<IpAddr, P2pError>> {
        Box::pin(async move {
            let nat = self.0.wait().await?;
            nat.external_ip().await
        })
    }
}

pub(crate) fn start_autodisc<F>(what: impl Into<String>, doit: F) -> Arc<dyn Nat>
where
    F: FnOnce() -> BoxFuture<'static, Option<Arc<dyn Nat>>> + Send + 'static,
{
    let ad = Arc::new(AutoDisc {
        what: what.into(),
        mu: Mutex::new(AutoDiscState {
            started: false,
            done: false,
            found: None,
        }),
        probe: Mutex::new(Some(Box::new(doit))),
        notify: Notify::new(),
        task: Mutex::new(None),
    });
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        ad.spawn_probe(&handle);
    }
    Arc::new(AutoDiscHandle(ad))
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use super::*;

    /// Port of Go `TestAutoDiscRace` (`p2p/legacy/nat/nat_test.go`).
    #[tokio::test]
    async fn auto_disc_race() {
        let ad = start_autodisc("thing", || {
            Box::pin(async {
                tokio::time::sleep(Duration::from_millis(150)).await;
                Some(ext_ip(IpAddr::V4(Ipv4Addr::new(33, 44, 55, 66))))
            })
        });

        let (tx, mut rx) = tokio::sync::mpsc::channel(50);
        for _ in 0..50 {
            let ad = Arc::clone(&ad);
            let tx = tx.clone();
            tokio::spawn(async move {
                let res = ad.external_ip().await;
                let _ = tx.send(res).await;
            });
        }
        drop(tx);

        let want = IpAddr::V4(Ipv4Addr::new(33, 44, 55, 66));
        let received = tokio::time::timeout(Duration::from_secs(2), async {
            let mut count = 0usize;
            while let Some(res) = rx.recv().await {
                let ip = res.expect("unexpected external_ip error");
                assert_eq!(ip, want);
                count += 1;
            }
            count
        })
        .await
        .expect("deadline exceeded");
        assert_eq!(received, 50);
        assert_eq!(ad.to_string(), "ExtIP(33.44.55.66)");
    }

    #[tokio::test]
    async fn parse_specs() {
        assert!(parse("").unwrap().is_none());
        assert!(parse("none").unwrap().is_none());
        assert!(parse("OFF").unwrap().is_none());

        let ext = parse("extip:77.12.33.4").unwrap().unwrap();
        assert_eq!(
            ext.external_ip().await.unwrap(),
            IpAddr::V4(Ipv4Addr::new(77, 12, 33, 4))
        );
        assert_eq!(ext.to_string(), "ExtIP(77.12.33.4)");

        assert!(parse("extip").is_err());
        assert!(parse("extip:not-an-ip").is_err());
        assert!(parse("bogus").is_err());

        let pmp_fixed = parse("pmp:192.168.0.1").unwrap().unwrap();
        assert_eq!(pmp_fixed.to_string(), "NAT-PMP(192.168.0.1)");
    }
}
