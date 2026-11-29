//! Node identity, enode URL parsing, secp256k1 validation, and XOR distance helpers
//! (`p2p/discover/node.go`).

use std::cmp::Ordering;
use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use alloy_rlp::{BufMut, Decodable, Encodable, Header};
use k256::ecdsa::{SigningKey, VerifyingKey};
use k256::EncodedPoint;
use rand::Rng;

use zenon_common::crypto::{keccak256, secp256k1_recover_pubkey};

use crate::peer_error::P2pError;

pub const NODE_ID_BITS: usize = 512;

/// Unique 64-byte node identifier: uncompressed secp256k1 public key coordinates `(X || Y)`
/// without the leading `0x04` prefix (`discover.NodeID`).
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct NodeId(pub [u8; NODE_ID_BITS / 8]);

impl Default for NodeId {
    fn default() -> Self {
        Self([0u8; 64])
    }
}

impl NodeId {
    pub const ZERO: Self = Self([0u8; 64]);

    pub const fn as_bytes(&self) -> &[u8; 64] {
        &self.0
    }

    pub const fn is_zero(&self) -> bool {
        let mut i = 0;
        while i < 64 {
            if self.0[i] != 0 {
                return false;
            }
            i += 1;
        }
        true
    }

    /// Parses the secp256k1 public key represented by this `NodeId` (`NodeID.Pubkey`).
    ///
    /// Strictly rejects off-curve points, the zero point `(0, 0)`, and non-canonical
    /// encodings with `x >= P` or `y >= P` (CVE-2026-26314 / GO-2026-4507).
    pub fn pubkey(&self) -> Result<VerifyingKey, P2pError> {
        let mut uncompressed = [0u8; 65];
        uncompressed[0] = 0x04;
        uncompressed[1..].copy_from_slice(&self.0);
        let point = EncodedPoint::from_bytes(uncompressed)
            .map_err(|_| P2pError::other("not a point on the S256 curve"))?;
        VerifyingKey::from_encoded_point(&point)
            .map_err(|_| P2pError::other("not a point on the S256 curve"))
    }
}

impl fmt::Display for NodeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&hex::encode(self.0))
    }
}

impl fmt::Debug for NodeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "NodeId({})", hex::encode(&self.0[..8]))
    }
}

impl AsRef<[u8]> for NodeId {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

impl Encodable for NodeId {
    fn encode(&self, out: &mut dyn BufMut) {
        self.0.encode(out);
    }

    fn length(&self) -> usize {
        self.0.length()
    }
}

impl Decodable for NodeId {
    fn decode(buf: &mut &[u8]) -> alloy_rlp::Result<Self> {
        Ok(Self(<[u8; 64]>::decode(buf)?))
    }
}

/// Converts a hex string (optionally `0x`-prefixed) into a [`NodeId`] (`discover.HexID`).
pub fn hex_id(input: &str) -> Result<NodeId, P2pError> {
    let trimmed = input.strip_prefix("0x").unwrap_or(input);
    let decoded =
        hex::decode(trimmed).map_err(|e| P2pError::other(format!("invalid hex NodeID: {e}")))?;
    if decoded.len() != 64 {
        return Err(P2pError::other(format!(
            "wrong length, need 64 hex bytes, got {}",
            decoded.len()
        )));
    }
    let mut id = [0u8; 64];
    id.copy_from_slice(&decoded);
    Ok(NodeId(id))
}

/// Converts a hex string into a [`NodeId`], panicking if invalid (`discover.MustHexID`).
pub fn must_hex_id(input: &str) -> NodeId {
    hex_id(input).unwrap_or_else(|e| panic!("invalid NodeID: {e}"))
}

/// Marshals a secp256k1 verifying key into a 64-byte [`NodeId`] (`discover.PubkeyID`).
pub fn pubkey_id(pub_key: &VerifyingKey) -> NodeId {
    let uncompressed = pub_key.to_encoded_point(false);
    let bytes = uncompressed.as_bytes();
    debug_assert_eq!(bytes.len(), 65);
    let mut id = [0u8; 64];
    id.copy_from_slice(&bytes[1..65]);
    NodeId(id)
}

/// Marshals the public key of a secp256k1 signing key into a [`NodeId`].
pub fn privkey_id(priv_key: &SigningKey) -> NodeId {
    pubkey_id(priv_key.verifying_key())
}

/// Recovers the 64-byte [`NodeId`] from a 32-byte digest and 65-byte `[R || S || V]` signature
/// (`discover.recoverNodeID`).
pub fn recover_node_id(hash: &[u8; 32], sig: &[u8]) -> Result<NodeId, P2pError> {
    let pubkey = secp256k1_recover_pubkey(hash, sig)
        .map_err(|e| P2pError::other(format!("pubkey recovery failed: {e}")))?;
    if pubkey.len() != 65 {
        return Err(P2pError::other(format!(
            "recovered pubkey has {} bits, want {} bits",
            pubkey.len() * 8,
            65 * 8
        )));
    }
    let mut id = [0u8; 64];
    id.copy_from_slice(&pubkey[1..65]);
    Ok(NodeId(id))
}

/// Signs a 32-byte prehash with a secp256k1 private key returning `[R(32) || S(32) || V(1)]`.
pub fn sign_hash(hash: &[u8; 32], priv_key: &SigningKey) -> Result<[u8; 65], P2pError> {
    let (sig, recid) = priv_key
        .sign_prehash_recoverable(hash)
        .map_err(|e| P2pError::other(format!("secp256k1 sign failed: {e}")))?;
    let mut out = [0u8; 65];
    out[..64].copy_from_slice(&sig.to_bytes());
    out[64] = recid.to_byte();
    Ok(out)
}

/// Normalizes an IP address matching Go's `ip.To4()` (unwrapping IPv4-mapped IPv6).
pub fn normalize_ip(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V4(v4) => IpAddr::V4(v4),
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None => IpAddr::V6(v6),
        },
    }
}

/// Converts an `IpAddr` to raw RLP byte slice representation (4 bytes for IPv4, 16 for IPv6).
pub(crate) fn ip_to_bytes(ip: IpAddr) -> Vec<u8> {
    match normalize_ip(ip) {
        IpAddr::V4(v4) => v4.octets().to_vec(),
        IpAddr::V6(v6) => v6.octets().to_vec(),
    }
}

/// Parses raw RLP IP bytes into an `IpAddr` (accepting 4-byte IPv4, 16-byte IPv6, or empty -> 0.0.0.0).
pub(crate) fn ip_from_bytes(bytes: &[u8]) -> Result<IpAddr, alloy_rlp::Error> {
    match bytes.len() {
        0 => Ok(IpAddr::V4(Ipv4Addr::UNSPECIFIED)),
        4 => Ok(IpAddr::V4(Ipv4Addr::new(
            bytes[0], bytes[1], bytes[2], bytes[3],
        ))),
        16 => {
            let mut arr = [0u8; 16];
            arr.copy_from_slice(bytes);
            Ok(normalize_ip(IpAddr::V6(Ipv6Addr::from(arr))))
        }
        _ => Err(alloy_rlp::Error::Custom("invalid IP byte length")),
    }
}

/// Represents a host on the Zenon network (`discover.Node`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Node {
    pub ip: IpAddr,
    pub udp: u16,
    pub tcp: u16,
    pub id: NodeId,
    /// Cached `Keccak256(id)` for Kademlia XOR distance calculations.
    pub(crate) sha: [u8; 32],
}

impl Node {
    pub fn new(id: NodeId, ip: IpAddr, udp: u16, tcp: u16) -> Self {
        Self {
            ip: normalize_ip(ip),
            udp,
            tcp,
            id,
            sha: keccak256(&[&id.0]),
        }
    }

    pub fn udp_addr(&self) -> SocketAddr {
        SocketAddr::new(self.ip, self.udp)
    }

    pub fn tcp_addr(&self) -> SocketAddr {
        SocketAddr::new(self.ip, self.tcp)
    }

    pub fn sha(&self) -> [u8; 32] {
        self.sha
    }
}

impl fmt::Display for Node {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let host = SocketAddr::new(self.ip, self.tcp);
        write!(f, "enode://{}@{}", self.id, host)?;
        if self.udp != self.tcp {
            write!(f, "?discport={}", self.udp)?;
        }
        Ok(())
    }
}

impl Encodable for Node {
    fn encode(&self, out: &mut dyn BufMut) {
        let ip_bytes = ip_to_bytes(self.ip);
        let payload_len =
            ip_bytes.as_slice().length() + self.udp.length() + self.tcp.length() + self.id.length();
        Header {
            list: true,
            payload_length: payload_len,
        }
        .encode(out);
        ip_bytes.as_slice().encode(out);
        self.udp.encode(out);
        self.tcp.encode(out);
        self.id.encode(out);
    }

    fn length(&self) -> usize {
        let ip_bytes = ip_to_bytes(self.ip);
        let payload_len =
            ip_bytes.as_slice().length() + self.udp.length() + self.tcp.length() + self.id.length();
        Header {
            list: true,
            payload_length: payload_len,
        }
        .length()
            + payload_len
    }
}

impl Decodable for Node {
    fn decode(buf: &mut &[u8]) -> alloy_rlp::Result<Self> {
        let header = Header::decode(buf)?;
        if !header.list {
            return Err(alloy_rlp::Error::UnexpectedString);
        }
        if buf.len() < header.payload_length {
            return Err(alloy_rlp::Error::InputTooShort);
        }
        let mut payload = &buf[..header.payload_length];
        *buf = &buf[header.payload_length..];

        let ip_bytes = alloy_rlp::Bytes::decode(&mut payload)?;
        let ip = ip_from_bytes(&ip_bytes)?;
        let udp = u16::decode(&mut payload)?;
        let tcp = u16::decode(&mut payload)?;
        let id = NodeId::decode(&mut payload)?;
        if !payload.is_empty() {
            return Err(alloy_rlp::Error::UnexpectedLength);
        }
        Ok(Node::new(id, ip, udp, tcp))
    }
}

/// Parses an `enode://<hex-id>@<ip>:<tcp>[?discport=<udp>]` URL (`discover.ParseNode`).
pub fn parse_node(rawurl: &str) -> Result<Node, P2pError> {
    let (scheme, rest) = rawurl
        .split_once("://")
        .ok_or_else(|| P2pError::other("invalid URL scheme, want \"enode\""))?;
    if !scheme.eq_ignore_ascii_case("enode") {
        return Err(P2pError::other("invalid URL scheme, want \"enode\""));
    }

    let (user, host_and_query) = rest
        .split_once('@')
        .ok_or_else(|| P2pError::other("does not contain node ID"))?;

    let id = hex_id(user).map_err(|e| P2pError::other(format!("invalid node ID ({e})")))?;

    // Strip `#fragment` BEFORE `?query` (matching RFC 3986 / Go `url.Parse`, so
    // `...:30303#frag?discport=5` treats `?discport=5` as part of the fragment).
    let without_frag = host_and_query
        .split_once('#')
        .map_or(host_and_query, |(before, _)| before);

    let (host_port, query) = match without_frag.split_once('?') {
        Some((hp, q)) => (hp, Some(q)),
        None => (without_frag, None),
    };

    // Strip any path (`/`) after host:port cleanly if present.
    let host_port = host_port.split('/').next().unwrap_or(host_port);

    let (host, port_str) = split_host_port(host_port)
        .ok_or_else(|| P2pError::other(format!("invalid host: {host_port}")))?;

    let ip: IpAddr = host
        .parse()
        .map_err(|_| P2pError::other("invalid IP address"))?;
    let ip = normalize_ip(ip);

    let tcp_port = parse_decimal_u16(port_str).ok_or_else(|| P2pError::other("invalid port"))?;

    let mut udp_port = tcp_port;
    if let Some(q) = query {
        let q = q.split('#').next().unwrap_or(q);
        // Match Go `url.Values.Get("discport")`: take the FIRST `discport` occurrence.
        if let Some(first_val) = q.split('&').filter(|p| !p.is_empty()).find_map(|pair| {
            let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
            (k == "discport").then_some(v)
        }) {
            if !first_val.is_empty() {
                udp_port = parse_decimal_u16(first_val)
                    .ok_or_else(|| P2pError::other("invalid discport in query"))?;
            }
        }
    }

    Ok(Node::new(id, ip, udp_port, tcp_port))
}

fn parse_decimal_u16(s: &str) -> Option<u16> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse::<u16>().ok()
}

/// Parses an enode URL, panicking on failure (`discover.MustParseNode`).
pub fn must_parse_node(rawurl: &str) -> Node {
    parse_node(rawurl).unwrap_or_else(|e| panic!("invalid node URL: {e}"))
}

fn split_host_port(host_port: &str) -> Option<(&str, &str)> {
    if let Some(rest) = host_port.strip_prefix('[') {
        let (host, after) = rest.split_once("]:")?;
        Some((host, after))
    } else {
        let (host, port) = host_port.rsplit_once(':')?;
        if host.contains(':') {
            return None;
        }
        Some((host, port))
    }
}

/// Compares the XOR distances `a ^ target` vs `b ^ target` (`discover.distcmp`).
pub fn distcmp(target: &[u8; 32], a: &[u8; 32], b: &[u8; 32]) -> Ordering {
    for i in 0..32 {
        let da = a[i] ^ target[i];
        let db = b[i] ^ target[i];
        match da.cmp(&db) {
            Ordering::Equal => continue,
            ord => return ord,
        }
    }
    Ordering::Equal
}

/// Returns the logarithmic XOR distance between `a` and `b`, `log2(a ^ b)` (`discover.logdist`).
pub fn logdist(a: &[u8; 32], b: &[u8; 32]) -> usize {
    let mut lz = 0usize;
    for i in 0..32 {
        let x = a[i] ^ b[i];
        if x == 0 {
            lz += 8;
        } else {
            lz += x.leading_zeros() as usize;
            break;
        }
    }
    256 - lz
}

/// Returns a random 32-byte hash `b` such that `logdist(a, b) == n` (`discover.hashAtDistance`).
pub fn hash_at_distance(a: &[u8; 32], n: usize) -> [u8; 32] {
    if n == 0 {
        return *a;
    }
    assert!(n <= 256, "distance must be <= 256");
    let mut b = *a;
    let (pos, bit) = if n.is_multiple_of(8) {
        (32 - n / 8, 0x80u8)
    } else {
        (32 - n / 8 - 1, 1u8 << ((n % 8) - 1))
    };
    b[pos] ^= bit;
    let mut rng = rand::thread_rng();
    for slot in &mut b[pos + 1..] {
        *slot = rng.gen();
    }
    b
}

#[cfg(test)]
mod tests {
    use num_bigint::BigUint;
    use rand::rngs::OsRng;

    use super::*;

    fn secp256k1_p() -> BigUint {
        BigUint::parse_bytes(
            b"FFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFEFFFFFC2F",
            16,
        )
        .unwrap()
    }

    fn fill_32(v: &BigUint) -> [u8; 32] {
        let bytes = v.to_bytes_be();
        assert!(bytes.len() <= 32);
        let mut out = [0u8; 32];
        out[32 - bytes.len()..].copy_from_slice(&bytes);
        out
    }

    fn make_id(x: &BigUint, y: &BigUint) -> NodeId {
        let mut raw = [0u8; 64];
        raw[..32].copy_from_slice(&fill_32(x));
        raw[32..].copy_from_slice(&fill_32(y));
        NodeId(raw)
    }

    /// Port of Go `TestNodeIDPubkeyRejectsOutOfRangeAndOffCurve` (`p2p/discover/node_test.go`).
    #[test]
    fn node_id_pubkey_rejects_out_of_range_and_off_curve() {
        let p = secp256k1_p();

        let small_x_id = must_hex_id(
            "0000000000000000000000000000000000000000000000000000000000000001\
             4218f20ae6c646b363db68605822fb14264ca8d2587fdd6fbc750d587e76a7ee",
        );
        let small_y_id = must_hex_id(
            "1fe1e5ef3fceb5c135ab7741333ce5a6e80d68167653f6b2b24bcbcfaaaff507\
             0000000000000000000000000000000000000000000000000000000000000001",
        );

        // Control: canonical fixtures and freshly generated key succeed.
        small_x_id.pubkey().expect("small-x valid");
        small_y_id.pubkey().expect("small-y valid");

        let key = SigningKey::random(&mut OsRng);
        let gen_id = privkey_id(&key);
        let got_pub = gen_id.pubkey().expect("generated key valid");
        assert_eq!(got_pub, *key.verifying_key());

        let mut non_canonical_x = small_x_id;
        let x_plus_p = BigUint::from_bytes_be(&small_x_id.0[..32]) + &p;
        non_canonical_x.0[..32].copy_from_slice(&fill_32(&x_plus_p));

        let mut non_canonical_y = small_y_id;
        let y_plus_p = BigUint::from_bytes_be(&small_y_id.0[32..]) + &p;
        non_canonical_y.0[32..].copy_from_slice(&fill_32(&y_plus_p));

        let max_u256 = (BigUint::from(1u32) << 256) - BigUint::from(1u32);

        let invalid = [
            ("x = canonicalX + P", non_canonical_x),
            ("y = canonicalY + P", non_canonical_y),
            (
                "x == P",
                make_id(&p, &BigUint::from_bytes_be(&small_x_id.0[32..])),
            ),
            (
                "y == P",
                make_id(&BigUint::from_bytes_be(&small_y_id.0[..32]), &p),
            ),
            ("x == P and y == P", make_id(&p, &p)),
            ("x == 2^256-1", make_id(&max_u256, &BigUint::from(1u32))),
            ("y == 2^256-1", make_id(&BigUint::from(1u32), &max_u256)),
            ("zero point (0, 0)", NodeId::ZERO),
            (
                "off-curve (1, 2)",
                make_id(&BigUint::from(1u32), &BigUint::from(2u32)),
            ),
        ];

        for (name, id) in invalid {
            assert!(
                id.pubkey().is_err(),
                "NodeId::pubkey accepted invalid point: {name}"
            );
        }
    }

    #[test]
    fn parse_node_and_distance_helpers() {
        let key = SigningKey::random(&mut OsRng);
        let id = privkey_id(&key);

        let raw = format!("enode://{id}@10.3.58.6:30303?discport=30301");
        let n = parse_node(&raw).unwrap();
        assert_eq!(n.id, id);
        assert_eq!(n.ip, IpAddr::V4(Ipv4Addr::new(10, 3, 58, 6)));
        assert_eq!(n.tcp, 30303);
        assert_eq!(n.udp, 30301);
        assert_eq!(n.to_string(), raw);

        // Case-insensitive scheme (matching Go `url.Parse`).
        let upper = parse_node(&format!("ENODE://{id}@10.3.58.6:30303")).unwrap();
        assert_eq!(upper.tcp, 30303);
        assert_eq!(upper.udp, 30303);

        // Reject '+' sign on TCP port and discport (matching Go `strconv.ParseUint`).
        assert!(parse_node(&format!("enode://{id}@10.3.58.6:+30303")).is_err());
        assert!(parse_node(&format!("enode://{id}@10.3.58.6:30303?discport=+30301")).is_err());

        // Duplicate `discport` query params take the FIRST occurrence (matching Go `url.Values.Get`).
        let dup = parse_node(&format!(
            "enode://{id}@10.3.58.6:30303?discport=30301&discport=30302"
        ))
        .unwrap();
        assert_eq!(dup.udp, 30301);
        let empty_first = parse_node(&format!(
            "enode://{id}@10.3.58.6:30303?discport=&discport=30302"
        ))
        .unwrap();
        assert_eq!(empty_first.udp, 30303);

        // Fragment precedes query (RFC 3986 / Go `url.Parse`): `#frag?discport=5` ignores `?discport=5`.
        let frag_before_query =
            parse_node(&format!("enode://{id}@10.3.58.6:30303#frag?discport=5")).unwrap();
        assert_eq!(frag_before_query.tcp, 30303);
        assert_eq!(frag_before_query.udp, 30303);

        // RLP roundtrip
        let mut buf = Vec::new();
        n.encode(&mut buf);
        let dec = Node::decode(&mut buf.as_slice()).unwrap();
        assert_eq!(dec, n);

        // Distance helpers
        let base = [0x55u8; 32];
        assert_eq!(logdist(&base, &base), 0);
        for d in [1, 7, 8, 9, 128, 255, 256] {
            let h = hash_at_distance(&base, d);
            assert_eq!(logdist(&base, &h), d, "distance={d}");
        }
    }
}
