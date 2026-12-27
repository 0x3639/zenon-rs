//! Bootstrap multiaddr parsing (`p2p/libp2p/bootstrap.go`).

use zenon_common::go_fmt::go_quote;
use zenon_common::logs::targets;
use zenon_common::zwarn;

use crate::modern::multiaddr::{Multiaddr, MultiaddrError, Protocol as MaProtocol};
use crate::modern::noise::ModernPeerId;
use crate::peer_error::P2pError;

/// Parsed peer identity and dialable multiaddrs (`peer.AddrInfo` equivalent).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AddrInfo {
    pub id: ModernPeerId,
    pub addrs: Vec<Multiaddr>,
}

/// Parses a `/ip4/<ip>/tcp/<port>/p2p/<peer-id>` multiaddr string into an [`AddrInfo`]
/// (`ParseBootstrapPeer`).
pub fn parse_bootstrap_peer(maddr_str: &str) -> Result<AddrInfo, P2pError> {
    let mut maddr: Multiaddr = maddr_str.parse().map_err(|e: MultiaddrError| {
        let text = go_quote(maddr_str.trim_end_matches('/'));
        P2pError::other(format!("failed to parse multiaddr {text}: {}", e.0))
    })?;

    let pid = match maddr.pop() {
        Some(MaProtocol::P2p(pid)) => pid,
        _ => return Err(P2pError::other("invalid p2p multiaddr")),
    };

    let addrs = if maddr.is_empty() {
        Vec::new()
    } else {
        vec![maddr]
    };
    Ok(AddrInfo { id: pid, addrs })
}

/// The valid ones of the configured bootstrap peers (go-zenon-v1 `parsePeerAddrList`). Entries for
/// the legacy network and invalid ones are logged, empty ones are not.
pub fn parse_bootstrap_peers(maddrs: &[String]) -> Vec<AddrInfo> {
    let mut peers = Vec::with_capacity(maddrs.len());
    for raw in maddrs {
        let s = raw.trim();
        if s.is_empty() {
            continue;
        }
        if s.starts_with("enode://") {
            zwarn!(
                target: targets::P2P,
                addr = s,
                "libp2p: skipping legacy enode bootstrap entry"
            );
            continue;
        }
        match parse_bootstrap_peer(s) {
            Ok(peer) => peers.push(peer),
            Err(err) => zwarn!(
                target: targets::P2P,
                addr = s,
                err = %err,
                "libp2p: ignoring invalid bootstrap multiaddr"
            ),
        }
    }
    peers
}

#[cfg(test)]
mod tests {
    use super::*;

    const PEER_A: &str =
        "/ip4/172.30.0.10/tcp/35995/p2p/16Uiu2HAmRe2RazMPxYEV1A8Vs7LbVfNVMqBdiw7zgSkBLB3E2vQv";
    const PEER_B: &str =
        "/ip4/172.30.0.11/tcp/35995/p2p/16Uiu2HAmQroSuHiJbVYRSvdU3HCTGuSsy1a3s4Jzx6LMaTVRiyyW";

    /// Ports of Go `bootstrap_test.go`.
    #[test]
    fn bootstrap_parsing_cases() {
        let info = parse_bootstrap_peer(PEER_A).unwrap();
        assert_eq!(
            info.id.to_string(),
            "16Uiu2HAmRe2RazMPxYEV1A8Vs7LbVfNVMqBdiw7zgSkBLB3E2vQv"
        );
        assert_eq!(info.addrs.len(), 1);
        assert_eq!(info.addrs[0].to_string(), "/ip4/172.30.0.10/tcp/35995");

        for bad in [
            "",
            "/ip4/172.30.0.10/tcp/35995",
            "not-a-multiaddr",
            "enode://abc@1.2.3.4:35995",
        ] {
            assert!(parse_bootstrap_peer(bad).is_err(), "bad={bad}");
        }

        let peers = parse_bootstrap_peers(&[PEER_A.into(), PEER_B.into()]);
        assert_eq!(peers.len(), 2);
        assert_ne!(peers[0].id, peers[1].id);

        assert!(parse_bootstrap_peers(&[]).is_empty());

        let skipped_empty = parse_bootstrap_peers(&["".into(), PEER_A.into(), "   ".into()]);
        assert_eq!(skipped_empty.len(), 1);

        let around_invalid =
            parse_bootstrap_peers(&[PEER_A.into(), "garbage".into(), PEER_B.into()]);
        assert_eq!(around_invalid, peers);

        let skipped_enode = parse_bootstrap_peers(&[
            "enode://f0e3e1f507c7cc5a2d2cf0eb173c204c820786c7cecbc0118d1cf76e5eaba90348ce57e5c9dee35c27a40f5a44dafc61b8996f00bb33647c66f66c997ce6592b@206.188.197.194:35995".into(),
            PEER_A.into(),
        ]);
        assert_eq!(skipped_enode.len(), 1);

        let all_enode = parse_bootstrap_peers(&[
            "enode://abc@1.2.3.4:35995".into(),
            "enode://def@5.6.7.8:35995".into(),
        ]);
        assert!(all_enode.is_empty());

        let trimmed = parse_bootstrap_peers(&[format!("   {PEER_A}\n")]);
        assert_eq!(trimmed.len(), 1);

        let v6 = parse_bootstrap_peer(
            "/ip6/::1/tcp/35995/p2p/16Uiu2HAmRe2RazMPxYEV1A8Vs7LbVfNVMqBdiw7zgSkBLB3E2vQv",
        )
        .unwrap();
        assert_eq!(v6.addrs.len(), 1);
    }
}
