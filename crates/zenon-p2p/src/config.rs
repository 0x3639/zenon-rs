//! Network configuration defaults, seeder lists, backend modes, and node key persistence
//! (`p2p/config.go`).

use std::fs;
use std::path::Path;

use k256::ecdsa::SigningKey;
use serde::{Deserialize, Serialize};
use zenon_common::crypto::fill_random_bytes;
use zenon_common::encoding::hex::{decode_hex, encode_hex};
use zenon_common::logs::targets;
use zenon_common::zerror;

use crate::discover::{parse_node, Node};
use crate::peer_error::P2pError;

pub const DEFAULT_NODE_NAME: &str = "znn-node";

pub const DEFAULT_LISTEN_HOST: &str = "0.0.0.0";
pub const DEFAULT_LISTEN_PORT: u16 = 35995;
pub const DEFAULT_HTTP_PORT: u16 = 35997;
pub const DEFAULT_WS_PORT: u16 = 35998;

pub const DEFAULT_MIN_PEERS: usize = 8;
pub const DEFAULT_MAX_PEERS: usize = 60;
pub const DEFAULT_MAX_PENDING_PEERS: usize = 10;
pub const DEFAULT_MIN_CONNECTED_PEERS: usize = 16;

pub const DEFAULT_NET_DIR_NAME: &str = "network";
pub const DEFAULT_NET_PRIVATE_KEY_FILE: &str = "network-private-key";
pub const DEFAULT_PEERSTORE_DIR_NAME: &str = "libp2p-peerstore";

/// Default libp2p bootstrap peers (ships empty by default, matching `p2p/config.go`).
pub const DEFAULT_BOOTSTRAP_PEERS: &[&str] = &[];

/// Default legacy devp2p/RLPx mainnet seeders (`p2p/config.go`, pruned 2026-11-07).
pub const DEFAULT_SEEDERS: &[&str] = &[
    "enode://142031953ebc6209604418654b3bd0c7ba61ffb588eba6ab717bc4f3234b9c05846126310afaa6ac1633b076e76cd160106f23e5200597cee2cabfb93068c709@178.18.250.224:35995",
    "enode://895a7ad858af86a0f85578d549a41b35b8565da2833a3731e6605f2efbc90c08d7a12d44f808729d703ef14f99034e57c7261d1808a021810316ecd5b9153410@135.148.121.53:35995",
    "enode://11c31b91530e839225803adf857a027edb9dd9f61217e58231335bb0d4d6c2dcdc0e03f8d60017ac19493b8aae2cefcc430c26a463142d372df9cb45f22461a2@161.97.106.183:35995",
    "enode://0c5213f89c748aab5c39e63bdc65bd97bf446a5229e640086e2784217d24731d78ab53ee5316619dc4299ab759304c5859272d35cfab74fd9106753e0db3d14e@135.148.32.194:35995",
    "enode://8da3624a825e9cc3536c6065f06f0dd38c4703bf32299f171a1d0e69d249c887220b875e1a82a38f8ecb37971d6c6d7741889abe942a1ddef75ac9dce3aa0575@62.171.148.56:35995",
    "enode://db3de09472c37eb7ce6a73e161705534719cc59e589873950d187b301ed66232a47508167a97e2ea938c64a36b15ff6465ac912f84a8f817e69da975dd927100@167.99.45.34:35995",
    "enode://916aa48165071bf1e86bc4bca272c86e092e981d210b3d7a29b099bdbda1aec362f7e085e603c3ae6a25833b44000519658e8aaa72c9ad13477a2a548ebb62ad@167.99.47.146:35995",
    "enode://e65a83e5c4b3976f80b60ce39cb461fbfffa00b3d7390c654e30816713e6567e907aeb75c59130fb4369879ad6e072ff507cd7fe4a020c8ac6732ed61024915c@178.18.250.182:35995",
    "enode://2155ec9ee05593174451fa0109224f590b039811748274ea754eff2d541c6831cec4c4ab33184e0482e249c245707f88c2588722ca329556f19bfbaf8560be72@5.9.153.75:35995",
    "enode://0316e6152bed5773850c72a79a8eed9c4dd72966d6f5101e860fa73da6c9a064701964cf3e0a09420a60c38000497af4c43c0e1374bfe5120dee0180f7bc30ed@51.81.209.53:35995",
    "enode://a0cd4a6f5dc207a00e04ab115f2c76aeb7a09059a4b0a25906734e5f094d847436fc500f809ccf32df471a2cfed62e9be7b446b21abd971312bb9e176c548dd8@135.148.149.29:35995",
    "enode://58fd515a50e3b9b68322a87ad3b262ca74441e1dd41012aa851f82d76159fab1d071c78c993e2be9d50f86bd4dd951e779df58d5b19d3631c75087bf1fba475e@178.18.251.111:35995",
];

/// Selects which transport backend the switcher starts (`p2p.P2PBackend`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct P2pBackend(pub String);

impl P2pBackend {
    pub const AUTO: &'static str = "auto";
    pub const LIBP2P: &'static str = "libp2p";
    pub const LEGACY: &'static str = "legacy";

    pub fn auto() -> Self {
        Self(Self::AUTO.to_owned())
    }

    pub fn libp2p() -> Self {
        Self(Self::LIBP2P.to_owned())
    }

    pub fn legacy() -> Self {
        Self(Self::LEGACY.to_owned())
    }

    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

impl From<&str> for P2pBackend {
    fn from(s: &str) -> Self {
        Self(s.to_owned())
    }
}

impl From<String> for P2pBackend {
    fn from(s: String) -> Self {
        Self(s)
    }
}

/// Network configuration handed from the node layer to the P2P stack (`p2p.Net`).
#[derive(Clone, Debug)]
pub struct Net {
    pub private_key: Option<SigningKey>,
    pub private_key_file: String,
    pub max_peers: usize,
    pub min_peers: usize,
    pub min_connected_peers: usize,
    pub max_pending_peers: usize,
    pub name: String,
    pub seeders: Vec<String>,
    pub bootstrap_peers: Vec<String>,
    pub nat_port_map: bool,
    pub peerstore_dir: String,
    pub node_database: String,
    pub p2p_backend: P2pBackend,
    pub listen_addr: String,
    pub listen_port: u16,
}

impl Default for Net {
    fn default() -> Self {
        Self {
            private_key: None,
            private_key_file: String::new(),
            max_peers: DEFAULT_MAX_PEERS,
            min_peers: DEFAULT_MIN_PEERS,
            min_connected_peers: DEFAULT_MIN_CONNECTED_PEERS,
            max_pending_peers: DEFAULT_MAX_PENDING_PEERS,
            name: DEFAULT_NODE_NAME.to_owned(),
            seeders: DEFAULT_SEEDERS.iter().map(|s| (*s).to_owned()).collect(),
            bootstrap_peers: DEFAULT_BOOTSTRAP_PEERS
                .iter()
                .map(|s| (*s).to_owned())
                .collect(),
            nat_port_map: false,
            peerstore_dir: String::new(),
            node_database: String::new(),
            p2p_backend: P2pBackend::auto(),
            listen_addr: DEFAULT_LISTEN_HOST.to_owned(),
            listen_port: DEFAULT_LISTEN_PORT,
        }
    }
}

impl Net {
    /// Retrieves the configured secp256k1 private key, falling back to `private_key_file`
    /// or generating and persisting a new key (`Net.PrivateKey`).
    pub fn resolve_private_key(&self) -> SigningKey {
        if let Some(ref key) = self.private_key {
            return key.clone();
        }
        if self.private_key_file.is_empty() {
            return generate_key();
        }
        if let Ok(key) = load_ecdsa(&self.private_key_file) {
            return key;
        }
        let key = generate_key();
        if let Err(err) = save_ecdsa(&self.private_key_file, &key) {
            zerror!(
                target: targets::P2P,
                reason = %err,
                path = %self.private_key_file,
                "Failed to persist node key"
            );
        }
        key
    }

    /// Parses the configured legacy `seeders` into [`Node`] entries (`Net.Nodes`).
    pub fn nodes(&self) -> Result<Vec<Node>, P2pError> {
        let mut nodes = Vec::with_capacity(self.seeders.len());
        for seeder in &self.seeders {
            nodes.push(parse_node(seeder)?);
        }
        Ok(nodes)
    }
}

/// Loads a hex-encoded 32-byte secp256k1 private key from `path` (`go-ethereum/crypto.LoadECDSA`).
///
/// Mirrors Go `go-ethereum/crypto/crypto.go:210-224` (`readASCII` + `checkKeyFileEnd`) verbatim:
/// requires 64 ASCII hex characters (no `0x` prefix, no leading whitespace) followed by at most
/// two trailing `\r` or `\n` bytes in any combination (`""`, `"\n"`, `"\r"`, `"\r\n"`, `"\n\r"`,
/// `"\n\n"`, `"\r\r"`).
pub fn load_ecdsa(path: impl AsRef<Path>) -> Result<SigningKey, P2pError> {
    let raw_bytes = fs::read(path.as_ref())?;
    if raw_bytes.len() < 64 {
        return Err(P2pError::other(format!(
            "key file too short, want 64 hex characters (got {})",
            raw_bytes.len()
        )));
    }
    let (hex_bytes, trailer) = raw_bytes.split_at(64);
    if trailer.len() > 2 || !trailer.iter().all(|&b| b == b'\n' || b == b'\r') {
        return Err(P2pError::other(
            "invalid trailing characters at end of key file",
        ));
    }
    if !hex_bytes.iter().all(|b| b.is_ascii_hexdigit()) {
        return Err(P2pError::other("invalid hex character in private key file"));
    }
    let hex_str = std::str::from_utf8(hex_bytes)
        .map_err(|e| P2pError::other(format!("invalid hex key: {e}")))?;
    let raw = decode_hex(hex_str).map_err(|e| P2pError::other(format!("invalid hex key: {e}")))?;
    SigningKey::from_slice(&raw)
        .map_err(|e| P2pError::other(format!("invalid secp256k1 private key: {e}")))
}

/// Saves a 32-byte secp256k1 private key as 64 lowercase hex characters (`go-ethereum/crypto.SaveECDSA`).
pub fn save_ecdsa(path: impl AsRef<Path>, key: &SigningKey) -> Result<(), P2pError> {
    let path = path.as_ref();
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let encoded = encode_hex(&key.to_bytes());
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(path)?;
        file.write_all(encoded.as_bytes())?;
        file.sync_all()?;
    }
    #[cfg(not(unix))]
    {
        fs::write(path, encoded.as_bytes())?;
    }
    Ok(())
}

/// Generates a fresh random secp256k1 keypair (`go-ethereum/crypto.GenerateKey`).
pub fn generate_key() -> SigningKey {
    let mut raw = [0u8; 32];
    loop {
        fill_random_bytes(&mut raw).expect("OS CSPRNG unavailable for secp256k1 key generation");
        if let Ok(key) = SigningKey::from_slice(&raw) {
            return key;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

    use super::*;
    use crate::discover::NodeId;

    fn is_public_unicast(ip: IpAddr) -> bool {
        match ip {
            IpAddr::V4(v4) => {
                let o = v4.octets();
                if v4.is_unspecified()
                    || v4.is_loopback()
                    || v4.is_private()
                    || v4.is_link_local()
                    || v4.is_multicast()
                    || v4.is_broadcast()
                    || v4.is_documentation()
                {
                    return false;
                }
                // 0.0.0.0/8 ("this" network)
                if o[0] == 0 {
                    return false;
                }
                // 100.64.0.0/10 (shared address space)
                if o[0] == 100 && (o[1] & 0xc0) == 64 {
                    return false;
                }
                // 192.0.0.0/24 (IETF protocol assignments)
                if o[0] == 192 && o[1] == 0 && o[2] == 0 {
                    return false;
                }
                // 192.88.99.0/24 (deprecated 6to4 relay anycast)
                if o[0] == 192 && o[1] == 88 && o[2] == 99 {
                    return false;
                }
                // 198.18.0.0/15 (benchmarking)
                if o[0] == 198 && (o[1] & 0xfe) == 18 {
                    return false;
                }
                // 240.0.0.0/4 (reserved)
                if o[0] >= 240 {
                    return false;
                }
                true
            }
            IpAddr::V6(v6) => {
                if let Some(v4) = v6.to_ipv4_mapped() {
                    return is_public_unicast(IpAddr::V4(v4));
                }
                let s = v6.segments();
                // Must be in 2000::/3 global unicast allocation.
                if (s[0] & 0xe000) != 0x2000 {
                    return false;
                }
                // Exclude 2001::/23 (includes 2001:0::/32 Teredo and 2001:1::/32).
                if s[0] == 0x2001 && (s[1] & 0xfe00) == 0 {
                    return false;
                }
                // Exclude 2001:db8::/32 (documentation).
                if s[0] == 0x2001 && s[1] == 0x0db8 {
                    return false;
                }
                // Exclude 2002::/16 (6to4).
                if s[0] == 0x2002 {
                    return false;
                }
                // Exclude 3fff::/20 (documentation).
                if s[0] == 0x3fff && (s[1] & 0xf000) == 0 {
                    return false;
                }
                true
            }
        }
    }

    #[test]
    fn default_seeders_are_valid_and_unique() {
        assert!(!DEFAULT_SEEDERS.is_empty());

        let mut urls: HashMap<&str, usize> = HashMap::new();
        let mut ids: HashMap<NodeId, usize> = HashMap::new();
        let mut udp_endpoints: HashMap<String, usize> = HashMap::new();
        let mut tcp_endpoints: HashMap<String, usize> = HashMap::new();

        for (i, &url) in DEFAULT_SEEDERS.iter().enumerate() {
            assert!(
                urls.insert(url, i).is_none(),
                "seeder {i} duplicates URL {url}"
            );
            let node = parse_node(url).unwrap_or_else(|e| panic!("seeder {i} invalid: {e}"));
            node.id
                .pubkey()
                .unwrap_or_else(|e| panic!("seeder {i} invalid pubkey: {e}"));
            assert!(
                is_public_unicast(node.ip),
                "seeder {i} non-public IP {}",
                node.ip
            );
            assert!(node.tcp != 0 && node.udp != 0);
            assert!(ids.insert(node.id, i).is_none(), "seeder {i} reuses NodeID");

            let udp = format!("{}:{}", node.ip, node.udp);
            assert!(udp_endpoints.insert(udp, i).is_none());
            let tcp = format!("{}:{}", node.ip, node.tcp);
            assert!(tcp_endpoints.insert(tcp, i).is_none());
        }

        let net = Net::default();
        let nodes = net.nodes().unwrap();
        assert_eq!(nodes.len(), DEFAULT_SEEDERS.len());
    }

    #[test]
    fn test_is_public_unicast() {
        let cases = [
            ("178.18.250.224", true),
            ("5.9.153.75", true),
            ("2a01:4f8::1", true),
            ("0.0.0.0", false),
            ("127.0.0.1", false),
            ("10.0.0.1", false),
            ("172.16.0.1", false),
            ("192.168.1.1", false),
            ("169.254.0.1", false),
            ("100.64.0.1", false),
            ("192.0.2.1", false),
            ("198.51.100.1", false),
            ("203.0.113.1", false),
            ("198.18.0.1", false),
            ("224.0.0.1", false),
            ("255.255.255.255", false),
            ("::1", false),
            ("fe80::1", false),
            ("fc00::1", false),
            ("2001:db8::1", false),
            ("192.0.0.8", false),
            ("240.0.0.1", false),
            ("192.88.99.1", false),
            ("::ffff:10.0.0.1", false),
            ("64:ff9b::1", false),
            ("64:ff9b:1::1", false),
            ("100::1", false),
            ("5f00::1", false),
            ("2001::1", false),
            ("2002::1", false),
            ("3fff::1", false),
            ("2606:4700::1", true),
        ];
        for (ip_str, want) in cases {
            let ip: IpAddr = ip_str.parse().unwrap();
            assert_eq!(is_public_unicast(ip), want, "ip={ip_str}");
        }
        // Sanity check IPv4/IPv6 constructors used cleanly
        assert!(!is_public_unicast(IpAddr::V4(Ipv4Addr::LOCALHOST)));
        assert!(!is_public_unicast(IpAddr::V6(Ipv6Addr::LOCALHOST)));
    }

    #[test]
    fn key_save_and_load_roundtrip() {
        let dir = zenon_common::fs_lock::ScratchDir::new("p2p_key_roundtrip").unwrap();
        let path = dir.path().join("network-private-key");
        let net = Net {
            private_key_file: path.to_string_lossy().into_owned(),
            ..Net::default()
        };
        let k1 = net.resolve_private_key();
        let k2 = net.resolve_private_key();
        assert_eq!(k1.to_bytes(), k2.to_bytes());

        // Mirror Go `checkKeyFileEnd`: up to two trailing `\r` or `\n` bytes in any combination
        // are valid; 3+ bytes, spaces, leading whitespace, or `0x` prefix are rejected.
        let hex_key = encode_hex(&k1.to_bytes());
        for (name, trailer) in [
            ("empty", ""),
            ("lf", "\n"),
            ("cr", "\r"),
            ("crlf", "\r\n"),
            ("lfcr", "\n\r"),
            ("lflf", "\n\n"),
            ("crcr", "\r\r"),
        ] {
            let p = dir.path().join(format!("key-{name}"));
            fs::write(&p, format!("{hex_key}{trailer}")).unwrap();
            assert_eq!(
                load_ecdsa(&p).unwrap().to_bytes(),
                k1.to_bytes(),
                "load_ecdsa should accept trailer {name:?}"
            );
        }

        // `resolve_private_key` must preserve an existing `\n\n` key file without overwriting!
        let dbl_lf_path = dir.path().join("key-resolve-lflf");
        let dbl_lf_bytes = format!("{hex_key}\n\n").into_bytes();
        fs::write(&dbl_lf_path, &dbl_lf_bytes).unwrap();
        let net_existing = Net {
            private_key_file: dbl_lf_path.to_string_lossy().into_owned(),
            ..Net::default()
        };
        let resolved = net_existing.resolve_private_key();
        assert_eq!(resolved.to_bytes(), k1.to_bytes());
        assert_eq!(
            fs::read(&dbl_lf_path).unwrap(),
            dbl_lf_bytes,
            "resolve_private_key must not overwrite a valid \\n\\n key file"
        );

        for (name, content) in [
            ("triple_lf", format!("{hex_key}\n\n\n")),
            ("trailing_space", format!("{hex_key} ")),
            ("0x_prefix", format!("0x{hex_key}")),
            ("leading_space", format!(" {hex_key}")),
            ("lf_then_space", format!("{hex_key}\n ")),
        ] {
            let p = dir.path().join(format!("bad-{name}"));
            fs::write(&p, content).unwrap();
            assert!(load_ecdsa(&p).is_err(), "load_ecdsa should reject {name}");
        }
    }
}
