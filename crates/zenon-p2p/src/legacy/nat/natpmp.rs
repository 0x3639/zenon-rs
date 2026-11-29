//! RFC 6886 NAT-PMP client and gateway discovery (`p2p/legacy/nat/natpmp.go`).

use std::fmt;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4};
use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use tokio::net::UdpSocket;

use super::Nat;
use crate::peer_error::P2pError;

const NATPMP_PORT: u16 = 5351;
const NATPMP_VERSION: u8 = 0;
const OP_EXTERNAL_ADDR: u8 = 0;
const OP_MAP_UDP: u8 = 1;
const OP_MAP_TCP: u8 = 2;
const INITIAL_RETRY_MS: u64 = 250;
const MAX_RETRIES: usize = 5;

/// NAT-PMP port mapper for a specific gateway IP (`nat.pmp`).
#[derive(Clone, Debug)]
pub struct Pmp {
    gw: IpAddr,
}

impl Pmp {
    pub fn new(gw: IpAddr) -> Self {
        Self { gw }
    }

    async fn rpc(&self, req: &[u8], expected_len: usize) -> Result<Vec<u8>, P2pError> {
        let gw_v4 = match self.gw {
            IpAddr::V4(v4) => v4,
            IpAddr::V6(_) => {
                return Err(P2pError::other("NAT-PMP requires an IPv4 gateway address"));
            }
        };
        let target = SocketAddr::V4(SocketAddrV4::new(gw_v4, NATPMP_PORT));
        let sock = UdpSocket::bind("0.0.0.0:0").await?;
        let expected_opcode = req[1] | 0x80;

        let mut timeout_ms = INITIAL_RETRY_MS;
        let mut buf = vec![0u8; 64];

        for _ in 0..MAX_RETRIES {
            sock.send_to(req, target).await?;
            let deadline = tokio::time::Instant::now() + Duration::from_millis(timeout_ms);
            loop {
                let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
                if rem.is_zero() {
                    break;
                }
                match tokio::time::timeout(rem, sock.recv_from(&mut buf)).await {
                    Ok(Ok((n, from))) => {
                        if from.ip() != IpAddr::V4(gw_v4) {
                            continue;
                        }
                        if n < 4 || buf[0] != NATPMP_VERSION || buf[1] != expected_opcode {
                            continue;
                        }
                        let result_code = u16::from_be_bytes([buf[2], buf[3]]);
                        if result_code != 0 {
                            return Err(P2pError::other(format!(
                                "NAT-PMP error result code: {result_code}"
                            )));
                        }
                        if n < expected_len {
                            return Err(P2pError::other(format!(
                                "NAT-PMP short response: got {n}, expected {expected_len}"
                            )));
                        }
                        return Ok(buf[..n].to_vec());
                    }
                    Ok(Err(err)) => return Err(P2pError::Io(err)),
                    Err(_) => break,
                }
            }
            timeout_ms = timeout_ms.saturating_mul(2);
        }
        Err(P2pError::other("NAT-PMP request timed out"))
    }

    async fn get_external_address(&self) -> Result<Ipv4Addr, P2pError> {
        let req = [NATPMP_VERSION, OP_EXTERNAL_ADDR];
        let resp = self.rpc(&req, 12).await?;
        Ok(Ipv4Addr::new(resp[8], resp[9], resp[10], resp[11]))
    }

    async fn add_port_mapping(
        &self,
        protocol: &str,
        internal_port: u16,
        external_port: u16,
        lifetime_secs: u32,
    ) -> Result<(), P2pError> {
        let opcode = match protocol.to_ascii_lowercase().as_str() {
            "udp" => OP_MAP_UDP,
            "tcp" => OP_MAP_TCP,
            other => {
                return Err(P2pError::other(format!(
                    "NAT-PMP unknown protocol {other:?}"
                )));
            }
        };
        let mut req = [0u8; 12];
        req[0] = NATPMP_VERSION;
        req[1] = opcode;
        req[4..6].copy_from_slice(&internal_port.to_be_bytes());
        req[6..8].copy_from_slice(&external_port.to_be_bytes());
        req[8..12].copy_from_slice(&lifetime_secs.to_be_bytes());
        let _ = self.rpc(&req, 16).await?;
        Ok(())
    }
}

impl fmt::Display for Pmp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "NAT-PMP({})", self.gw)
    }
}

impl Nat for Pmp {
    fn add_mapping(
        &self,
        protocol: &str,
        extport: u16,
        intport: u16,
        _name: &str,
        lifetime: Duration,
    ) -> BoxFuture<'_, Result<(), P2pError>> {
        let protocol = protocol.to_owned();
        Box::pin(async move {
            if lifetime.is_zero() {
                return Err(P2pError::other("lifetime must not be <= 0"));
            }
            let secs = u32::try_from(lifetime.as_secs()).unwrap_or(u32::MAX);
            // Note: matches Go's natpmp.go:53 where (intport, extport) are passed to NAT-PMP.
            self.add_port_mapping(&protocol, intport, extport, secs)
                .await
        })
    }

    fn delete_mapping(
        &self,
        protocol: &str,
        _extport: u16,
        intport: u16,
    ) -> BoxFuture<'_, Result<(), P2pError>> {
        let protocol = protocol.to_owned();
        Box::pin(async move { self.add_port_mapping(&protocol, intport, 0, 0).await })
    }

    fn external_ip(&self) -> BoxFuture<'_, Result<IpAddr, P2pError>> {
        Box::pin(async move {
            let ip = self.get_external_address().await?;
            Ok(IpAddr::V4(ip))
        })
    }
}

/// Probes candidate LAN gateways for NAT-PMP within a 1-second timeout (`nat.discoverPMP`).
pub(crate) async fn discover_pmp() -> Option<Arc<dyn Nat>> {
    let gws = potential_gateways();
    if gws.is_empty() {
        return None;
    }
    let (tx, mut rx) = tokio::sync::mpsc::channel::<Option<Pmp>>(gws.len());
    for gw in &gws {
        let gw = *gw;
        let tx = tx.clone();
        tokio::spawn(async move {
            let client = Pmp::new(IpAddr::V4(gw));
            match tokio::time::timeout(Duration::from_secs(1), client.get_external_address()).await
            {
                Ok(Ok(_)) => {
                    let _ = tx.send(Some(client)).await;
                }
                _ => {
                    let _ = tx.send(None).await;
                }
            }
        });
    }
    drop(tx);

    let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
    for _ in 0..gws.len() {
        let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
        if rem.is_zero() {
            return None;
        }
        match tokio::time::timeout(rem, rx.recv()).await {
            Ok(Some(Some(client))) => return Some(Arc::new(client)),
            Ok(Some(None)) => continue,
            _ => return None,
        }
    }
    None
}

fn is_rfc1918(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    o[0] == 10 || (o[0] == 172 && (16..=31).contains(&o[1])) || (o[0] == 192 && o[1] == 168)
}

/// Estimates candidate LAN `.1` gateway addresses matching Go's `potentialGateways`.
fn potential_gateways() -> Vec<Ipv4Addr> {
    let mut gws = Vec::new();
    // Connect UDP sockets (no packets transmitted) to discover active local interface IPv4s.
    for probe in [
        "192.168.0.1:80",
        "10.0.0.1:80",
        "172.16.0.1:80",
        "1.1.1.1:80",
    ] {
        if let Ok(sock) = std::net::UdpSocket::bind("0.0.0.0:0") {
            if sock.connect(probe).is_ok() {
                if let Ok(SocketAddr::V4(local)) = sock.local_addr() {
                    let ip = *local.ip();
                    if is_rfc1918(ip) {
                        let o = ip.octets();
                        let gw = Ipv4Addr::new(o[0], o[1], o[2], 1);
                        if !gws.contains(&gw) {
                            gws.push(gw);
                        }
                    }
                }
            }
        }
    }
    gws
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn pmp_rejects_zero_lifetime() {
        let pmp = Pmp::new(IpAddr::V4(Ipv4Addr::LOCALHOST));
        let err = pmp
            .add_mapping("TCP", 35995, 35995, "test", Duration::ZERO)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("lifetime"));
    }
}
