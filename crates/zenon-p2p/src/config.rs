//! Network configuration defaults, seeder lists, backend modes, and node key persistence
//! (`p2p/config.go`).

use std::io;
use std::path::Path;

use k256::ecdsa::SigningKey;
use serde::{Deserialize, Serialize};
use zenon_common::crypto::fill_random_bytes;
use zenon_common::encoding::hex::{decode_hex, encode_hex};
use zenon_common::go_fmt::{go_code_point, go_trim_space};
use zenon_common::go_fs::{go_filepath_dir, go_mkdir_all_0700, go_read_file, GoTempFile};
use zenon_common::letter_case::to_lower;
use zeroize::{Zeroize, Zeroizing};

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

    /// The backend that is meant (go-zenon-v1 `switcher.NewServer`): in any case, with spaces
    /// around it, and `auto` if empty. `None` if there is no such backend.
    pub fn normalized(&self) -> Option<Self> {
        let mode = to_lower(self.0.trim());
        match mode.as_str() {
            "" => Some(Self::auto()),
            Self::AUTO | Self::LIBP2P | Self::LEGACY => Some(Self(mode)),
            _ => None,
        }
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
    /// Retrieves the configured secp256k1 private key, falling back to the one in
    /// `private_key_file`. Only if that file is missing, a new key is generated and saved there; a
    /// damaged one is an error and stays as it is (go-zenon-v1 `LoadOrGeneratePrivateKey`).
    pub fn resolve_private_key(&self) -> Result<SigningKey, P2pError> {
        if let Some(ref key) = self.private_key {
            return Ok(key.clone());
        }
        if self.private_key_file.is_empty() {
            return Ok(generate_key());
        }
        match go_read_file(Path::new(&self.private_key_file)).map(Zeroizing::new) {
            Ok(raw) => parse_network_key(&raw),
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                let key = generate_key();
                save_ecdsa(&self.private_key_file, &key)?;
                Ok(key)
            }
            Err(err) => Err(P2pError::other(err.to_string())),
        }
    }
}

/// `p2p.ErrInvalidPrivateKey`.
const INVALID_NETWORK_KEY: &str = "p2p: invalid network private key";

/// Loads the network key at `path`: 64 hex digits, with white space around them (go-zenon-v1
/// `LoadPrivateKey`).
pub fn load_ecdsa(path: impl AsRef<Path>) -> Result<SigningKey, P2pError> {
    let raw = go_read_file(path.as_ref()).map_err(|err| P2pError::other(err.to_string()))?;
    parse_network_key(&Zeroizing::new(raw))
}

fn parse_network_key(raw: &[u8]) -> Result<SigningKey, P2pError> {
    let invalid = |reason| P2pError::other(format!("{INVALID_NETWORK_KEY}: {reason}"));
    let digits = go_trim_space(raw);
    if digits.len() != 64 {
        let len = digits.len();
        return Err(invalid(format!("expected 64 hex chars, got {len}")));
    }
    if let Some(byte) = digits.iter().find(|byte| !byte.is_ascii_hexdigit()) {
        let byte = go_code_point((*byte).into());
        return Err(invalid(format!("encoding/hex: invalid byte: {byte}")));
    }
    let digits = str::from_utf8(digits).expect("hex digits");
    let scalar = Zeroizing::new(decode_hex(digits).map_err(|e| invalid(e.to_string()))?);
    network_key(&scalar)
}

/// The network key with the 32 bytes of `scalar` (go-zenon-v1 `PrivateKeyFromBytes`).
pub fn network_key(scalar: &[u8]) -> Result<SigningKey, P2pError> {
    let invalid = |reason| P2pError::other(format!("{INVALID_NETWORK_KEY}: {reason}"));
    let len = scalar.len();
    if len != 32 {
        return Err(invalid(format!("expected 32 bytes, got {len}")));
    }
    let key = SigningKey::from_slice(scalar);
    key.map_err(|_| invalid("crypto: invalid secp256k1 scalar".into()))
}

/// Writes `key` to `path` as 64 hex digits, readable by the owner only. A file that is there is
/// replaced at once (go-zenon-v1 `SavePrivateKey`).
pub fn save_ecdsa(path: impl AsRef<Path>, key: &SigningKey) -> Result<(), P2pError> {
    let path = path.as_ref();
    let step =
        |step: &'static str| move |err: io::Error| P2pError::other(format!("p2p: {step}: {err}"));
    let dir = go_filepath_dir(&path.to_string_lossy());
    let dir = Path::new(&dir);
    go_mkdir_all_0700(dir).map_err(step("creating key directory"))?;
    let mut file = GoTempFile::create(dir, ".network-private-key-*.tmp")
        .map_err(step("creating temp key file"))?;
    file.chmod(0o600).map_err(step("chmod temp key file"))?;
    let mut scalar = key.to_bytes();
    let digits = Zeroizing::new(encode_hex(&scalar));
    scalar[..].zeroize();
    file.write(digits.as_bytes())
        .map_err(step("writing temp key file"))?;
    file.sync().map_err(step("syncing temp key file"))?;
    file.persist(path).map_err(step("renaming key file"))
}

/// Generates a fresh random secp256k1 keypair (`go-ethereum/crypto.GenerateKey`).
pub fn generate_key() -> SigningKey {
    let mut raw = Zeroizing::new([0u8; 32]);
    loop {
        fill_random_bytes(raw.as_mut_slice())
            .expect("OS CSPRNG unavailable for secp256k1 key generation");
        if let Ok(key) = SigningKey::from_slice(raw.as_slice()) {
            return key;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::fs;
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

    use super::*;
    use crate::discover::{parse_node, NodeId};

    /// `PrivateKeyFromBytes` of go-zenon-v1.
    #[test]
    fn a_network_key_has_32_bytes() {
        let error = |scalar: &[u8]| network_key(scalar).map(|_| ()).unwrap_err().to_string();
        for (length, expected) in [
            (0, "expected 32 bytes, got 0"),
            (31, "expected 32 bytes, got 31"),
            (33, "expected 32 bytes, got 33"),
            (32, "crypto: invalid secp256k1 scalar"),
        ] {
            let text = format!("p2p: invalid network private key: {expected}");
            assert_eq!(error(&vec![0xff; length]), text);
        }
        assert!(network_key(&[1; 32]).is_ok());
    }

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

        assert_eq!(Net::default().seeders, DEFAULT_SEEDERS);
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
        let path = dir.path().join("sub/network-private-key");
        let net = Net {
            private_key_file: path.to_string_lossy().into_owned(),
            ..Net::default()
        };
        let k1 = net.resolve_private_key().unwrap();
        let k2 = net.resolve_private_key().unwrap();
        assert_eq!(k1.to_bytes(), k2.to_bytes());

        let other = generate_key();
        save_ecdsa(&path, &other).unwrap();
        assert_eq!(load_ecdsa(&path).unwrap().to_bytes(), other.to_bytes());
        let names = fs::read_dir(path.parent().unwrap()).unwrap();
        assert_eq!(names.count(), 1, "no temporary file is left");
    }

    /// go-zenon-v1 cleans the directory: `missing/..` is not created on the way.
    #[cfg(unix)]
    #[test]
    fn save_ecdsa_cleans_the_directory() {
        let dir = zenon_common::fs_lock::ScratchDir::new("p2p_network_keys").unwrap();
        let path = dir.path().join("missing/../key");
        let err = save_ecdsa(&path, &generate_key()).expect_err("no such directory");
        let text = err.to_string();
        assert!(
            text.starts_with("p2p: renaming key file: rename "),
            "{text}"
        );
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    /// Key files that the real go-zenon-v1 loads or refuses (`tools/go-v1-config/run.sh`).
    #[test]
    fn network_key_files_load_like_go_v1() {
        let fixture: serde_json::Value =
            serde_json::from_str(include_str!("../tests/fixtures/go_v1_network_keys.json"))
                .unwrap();
        let dir = zenon_common::fs_lock::ScratchDir::new("p2p_network_keys").unwrap();
        let path = dir.path().join("key");
        let files = fixture["files"].as_array().unwrap();
        assert_eq!(files.len(), 43);
        for file in files {
            let content = decode_hex(file["content"].as_str().unwrap()).unwrap();
            fs::write(&path, &content).unwrap();
            let got = match load_ecdsa(&path) {
                Ok(key) => ("key", encode_hex(&key.to_bytes())),
                Err(err) => ("error", err.to_string()),
            };
            let text = String::from_utf8_lossy(&content);
            assert_eq!(file[got.0].as_str(), Some(&*got.1), "{text:?}");
        }
    }
}
