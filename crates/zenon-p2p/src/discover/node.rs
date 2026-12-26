//! Node identity, enode URL parsing, secp256k1 validation, and XOR distance helpers
//! (`p2p/discover/node.go`).

use std::cmp::Ordering;
use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use k256::ecdsa::{SigningKey, VerifyingKey};
use k256::EncodedPoint;

use zenon_common::crypto::{keccak256, secp256k1_recover_pubkey};
use zenon_common::encoding::hex::{decode_hex_exact, encode_hex};
use zenon_common::go_fmt::go_quote;
use zenon_common::rand::WyRand;
use zenon_common::rlp::{self, RlpError};

use crate::message::{RlpDecode, RlpEncode};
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
        f.write_str(&encode_hex(&self.0))
    }
}

impl fmt::Debug for NodeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "NodeId({})", encode_hex(&self.0[..8]))
    }
}

impl AsRef<[u8]> for NodeId {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

impl RlpEncode for NodeId {
    fn rlp_encode(&self, out: &mut Vec<u8>) {
        rlp::encode_bytes(&self.0, out);
    }
}

impl RlpDecode for NodeId {
    fn rlp_decode(buf: &mut &[u8]) -> Result<Self, RlpError> {
        Ok(Self(rlp::decode_fixed_bytes::<64>(buf)?))
    }
}

/// Parses 128 hex digits, optionally after `0x` or `0X`, into the identity of a point on the
/// curve (go-zenon-v1 `ParseNodeID`).
pub fn hex_id(input: &str) -> Result<NodeId, P2pError> {
    let invalid = |why: String| P2pError::other(format!("p2p: invalid node ID: {why}"));
    let digits = match input.get(..2) {
        Some("0x" | "0X") if input.len() == 130 => &input[2..],
        _ => input,
    };
    if digits.len() != 128 {
        let got = digits.len();
        return Err(invalid(format!("expected 128 hex chars, got {got}")));
    }
    let id = NodeId(decode_hex_exact(digits).map_err(|e| invalid(e.to_string()))?);
    id.pubkey()
        .map_err(|_| invalid("crypto: invalid secp256k1 public key".to_owned()))?;
    Ok(id)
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
pub(crate) fn ip_from_bytes(bytes: &[u8]) -> Result<IpAddr, RlpError> {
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
        got => Err(RlpError::InvalidLength { expected: 4, got }),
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

impl RlpEncode for Node {
    fn rlp_encode(&self, out: &mut Vec<u8>) {
        let ip_bytes = ip_to_bytes(self.ip);
        let mut body = Vec::with_capacity(rlp::bytes_encoded_len(&ip_bytes) + 6 + 66);
        rlp::encode_bytes(&ip_bytes, &mut body);
        rlp::encode_u64(u64::from(self.udp), &mut body);
        rlp::encode_u64(u64::from(self.tcp), &mut body);
        self.id.rlp_encode(&mut body);
        rlp::encode_list_header(body.len(), out);
        out.extend_from_slice(&body);
    }
}

impl RlpDecode for Node {
    fn rlp_decode(buf: &mut &[u8]) -> Result<Self, RlpError> {
        let mut payload = rlp::decode_list_payload(buf)?;
        let ip_bytes = rlp::decode_bytes(&mut payload)?;
        if ip_bytes.is_empty() {
            return Err(RlpError::InvalidLength {
                expected: 4,
                got: 0,
            });
        }
        let ip = ip_from_bytes(ip_bytes)?;
        let udp = u16::rlp_decode(&mut payload)?;
        let tcp = u16::rlp_decode(&mut payload)?;
        let id = NodeId::rlp_decode(&mut payload)?;
        if !payload.is_empty() {
            return Err(RlpError::TrailingBytes);
        }
        Ok(Node::new(id, ip, udp, tcp))
    }
}

/// Decodes the `%XX` escapes of a URL component; `None` if one is malformed.
fn percent_decode(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len());
    let mut bytes = s.bytes();
    while let Some(b) = bytes.next() {
        if b != b'%' {
            out.push(b);
            continue;
        }
        let mut nibble = || (bytes.next()? as char).to_digit(16);
        out.push((nibble()? * 16 + nibble()?) as u8);
    }
    Some(out)
}

/// Returns the first `discport` of a URL query, if any. A malformed pair spoils the query.
fn discport(query: &str) -> Result<Option<String>, P2pError> {
    let invalid = || P2pError::other(format!("invalid query {query:?}"));
    let mut found = None;
    for pair in query.split('&') {
        if pair.contains(';') {
            return Err(invalid());
        }
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        let key = percent_decode(key).ok_or_else(invalid)?;
        let value = percent_decode(value).ok_or_else(invalid)?;
        if key == b"discport" && found.is_none() {
            found = Some(String::from_utf8_lossy(&value).into_owned());
        }
    }
    Ok(found)
}

/// Parses an `enode://<hex-id>@<ip>:<tcp>[?discport=<udp>]` URL (go-zenon-v1 `ParseEnode`,
/// which reads it with `net/url`): a path, a fragment and other query keys are ignored, but
/// must be well-formed.
pub fn parse_node(rawurl: &str) -> Result<Node, P2pError> {
    parse_enode(rawurl).map_err(|e| P2pError::other(format!("p2p: invalid enode URL: {e}")))
}

fn parse_enode(rawurl: &str) -> Result<Node, P2pError> {
    let (url, fragment) = rawurl.split_once('#').unwrap_or((rawurl, ""));
    if url.bytes().any(|b| b.is_ascii_control()) {
        return Err(P2pError::other("invalid control character in URL"));
    }
    let (scheme, rest) = split_scheme(url)
        .map_err(|why| P2pError::other(format!("parse {}: {why}", go_quote(url))))?;
    let scheme = scheme.to_ascii_lowercase();
    if scheme != "enode" {
        let why = format!("invalid scheme {scheme:?} (want \"enode\")");
        return Err(P2pError::other(why));
    }
    // Without `//` there is no host, and no user before it.
    let rest = rest
        .strip_prefix("//")
        .ok_or_else(|| P2pError::other("missing node ID"))?;
    let (rest, query) = rest.split_once('?').unwrap_or((rest, ""));
    let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
    if percent_decode(path).is_none() || percent_decode(fragment).is_none() {
        return Err(P2pError::other("invalid URL escape"));
    }

    let (user, host_port) = authority
        .rsplit_once('@')
        .ok_or_else(|| P2pError::other("missing node ID"))?;
    if user.contains(':') {
        return Err(P2pError::other("unexpected password in userinfo"));
    }
    let user = percent_decode(user)
        .and_then(|user| String::from_utf8(user).ok())
        .ok_or_else(|| P2pError::other("invalid URL escape"))?;
    let id = hex_id(&user)?;

    let (host, port) = split_host_port(host_port)
        .ok_or_else(|| P2pError::other(format!("invalid host:port {host_port:?}")))?;
    if host.contains("%25") {
        let host = host.replace("%25", "%");
        let why = format!("IPv6 zone identifier not allowed in {host:?}");
        return Err(P2pError::other(why));
    }
    let not_an_ip = || P2pError::other(format!("host {host:?} is not a literal IP address"));
    let ip: IpAddr = host.parse().map_err(|_| not_an_ip())?;
    if ip.is_ipv4() && host_port.starts_with('[') {
        return Err(not_an_ip());
    }
    let tcp =
        parse_port(port).map_err(|e| P2pError::other(format!("invalid TCP port {port:?}: {e}")))?;
    let udp = match discport(query)? {
        Some(port) if !port.is_empty() => parse_port(&port)
            .map_err(|e| P2pError::other(format!("invalid discport {port:?}: {e}")))?,
        _ => tcp,
    };
    Ok(Node::new(id, ip, udp, tcp))
}

/// Splits off the scheme, which is empty if there is none (`getScheme` and the check for a colon in
/// `parse` of `net/url`).
fn split_scheme(url: &str) -> Result<(&str, &str), &'static str> {
    let Some((scheme, rest)) = url.split_once(':') else {
        return Ok(("", url));
    };
    if scheme.is_empty() {
        return Err("missing protocol scheme");
    }
    if scheme.contains(['/', '?']) {
        return Ok(("", url));
    }
    let valid = |b: u8| b.is_ascii_alphanumeric() || b"+-.".contains(&b);
    if !scheme.starts_with(|c: char| c.is_ascii_alphabetic()) || !scheme.bytes().all(valid) {
        return Err("first path segment in URL cannot contain colon");
    }
    Ok((scheme, rest))
}

/// `strconv.ParseUint(s, 10, 16)`. Rust's own parser would take a leading `+` too.
pub(crate) fn parse_port(s: &str) -> Result<u16, String> {
    let fail = |why| Err(format!("strconv.ParseUint: parsing {}: {why}", go_quote(s)));
    if s.is_empty() {
        return fail("invalid syntax");
    }
    let mut port = 0u16;
    for b in s.bytes() {
        if !b.is_ascii_digit() {
            return fail("invalid syntax");
        }
        let digit = u16::from(b - b'0');
        match port.checked_mul(10).and_then(|p| p.checked_add(digit)) {
            Some(p) => port = p,
            None => return fail("value out of range"),
        }
    }
    Ok(port)
}

/// Parses an enode URL, panicking on failure (`discover.MustParseNode`).
pub fn must_parse_node(rawurl: &str) -> Node {
    parse_node(rawurl).unwrap_or_else(|e| panic!("invalid node URL: {e}"))
}

/// `net.SplitHostPort`.
pub(crate) fn split_host_port(host_port: &str) -> Option<(&str, &str)> {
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
    let mut rng = WyRand::from_entropy();
    rng.fill_bytes(&mut b[pos + 1..]);
    b
}

#[cfg(test)]
mod tests {
    use zenon_common::encoding::hex::decode_hex;
    use zenon_common::math::U256;

    use super::*;
    use crate::config::generate_key;

    fn secp256k1_p() -> U256 {
        let bytes =
            decode_hex("FFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFEFFFFFC2F").unwrap();
        U256::from_be_slice(&bytes).unwrap()
    }

    fn fill_32(v: &U256) -> [u8; 32] {
        let mut out = [0u8; 32];
        v.to_be_bytes_into(&mut out);
        out
    }

    fn make_id(x: &U256, y: &U256) -> NodeId {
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

        let key = generate_key();
        let gen_id = privkey_id(&key);
        let got_pub = gen_id.pubkey().expect("generated key valid");
        assert_eq!(got_pub, *key.verifying_key());

        let mut non_canonical_x = small_x_id;
        let x_plus_p = U256::from_be_slice(&small_x_id.0[..32])
            .unwrap()
            .checked_add(p)
            .unwrap();
        non_canonical_x.0[..32].copy_from_slice(&fill_32(&x_plus_p));

        let mut non_canonical_y = small_y_id;
        let y_plus_p = U256::from_be_slice(&small_y_id.0[32..])
            .unwrap()
            .checked_add(p)
            .unwrap();
        non_canonical_y.0[32..].copy_from_slice(&fill_32(&y_plus_p));

        let max_u256 = U256::MAX;

        let invalid = [
            ("x = canonicalX + P", non_canonical_x),
            ("y = canonicalY + P", non_canonical_y),
            (
                "x == P",
                make_id(&p, &U256::from_be_slice(&small_x_id.0[32..]).unwrap()),
            ),
            (
                "y == P",
                make_id(&U256::from_be_slice(&small_y_id.0[..32]).unwrap(), &p),
            ),
            ("x == P and y == P", make_id(&p, &p)),
            ("x == 2^256-1", make_id(&max_u256, &U256::ONE)),
            ("y == 2^256-1", make_id(&U256::ONE, &max_u256)),
            ("zero point (0, 0)", NodeId::ZERO),
            ("off-curve (1, 2)", make_id(&U256::ONE, &U256::from_u64(2))),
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
        let key = generate_key();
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
        n.rlp_encode(&mut buf);
        let dec = Node::rlp_decode(&mut buf.as_slice()).unwrap();
        assert_eq!(dec, n);

        // Distance helpers
        let base = [0x55u8; 32];
        assert_eq!(logdist(&base, &base), 0);
        for d in [1, 7, 8, 9, 128, 255, 256] {
            let h = hash_at_distance(&base, d);
            assert_eq!(logdist(&base, &h), d, "distance={d}");
        }
    }

    /// go-zenon-v1 `ParseEnode` run on the same strings.
    #[test]
    fn parse_node_matches_go_parse_enode() {
        let id = "79be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798\
                  483ada7726a3c4655da4fbfc0e1108a8fd17b448a68554199c47d08ffb10d4b8";
        let x_is_p = format!(
            "fffffffffffffffffffffffffffffffffffffffffffffffffffffffefffffc2f{}",
            &id[64..]
        );
        let fill = |url: &str| {
            url.replace("OFF_CURVE", &"01".repeat(64))
                .replace("ZERO", &"00".repeat(64))
                .replace("X_IS_P", &x_is_p)
                .replace("ESCAPED", &format!("%37{}", &id[1..]))
                .replace("UPPER", &id.to_uppercase())
                .replace("ID", id)
        };
        let accepted = [
            ("enode://ID@192.0.2.10:35995", "enode://ID@192.0.2.10:35995"),
            (
                "enode://0xID@192.0.2.10:35995",
                "enode://ID@192.0.2.10:35995",
            ),
            (
                "enode://0XID@192.0.2.10:35995",
                "enode://ID@192.0.2.10:35995",
            ),
            (
                "enode://UPPER@192.0.2.10:35995",
                "enode://ID@192.0.2.10:35995",
            ),
            (
                "enode://ESCAPED@192.0.2.10:35995",
                "enode://ID@192.0.2.10:35995",
            ),
            ("ENODE://ID@192.0.2.10:35995", "enode://ID@192.0.2.10:35995"),
            (
                "enode://ID@[2001:db8::1]:35995",
                "enode://ID@[2001:db8::1]:35995",
            ),
            (
                "enode://ID@[2001:db8::1]:35995?discport=30301",
                "enode://ID@[2001:db8::1]:35995?discport=30301",
            ),
            (
                "enode://ID@[::ffff:192.0.2.1]:35995",
                "enode://ID@192.0.2.1:35995",
            ),
            ("enode://ID@192.0.2.10:65535", "enode://ID@192.0.2.10:65535"),
            ("enode://ID@192.0.2.10:0", "enode://ID@192.0.2.10:0"),
            (
                "enode://ID@192.0.2.10:035995",
                "enode://ID@192.0.2.10:35995",
            ),
            (
                "enode://ID@192.0.2.10:35995?discport=",
                "enode://ID@192.0.2.10:35995",
            ),
            (
                "enode://ID@192.0.2.10:35995?discport",
                "enode://ID@192.0.2.10:35995",
            ),
            (
                "enode://ID@192.0.2.10:35995?discport=30301",
                "enode://ID@192.0.2.10:35995?discport=30301",
            ),
            (
                "enode://ID@192.0.2.10:35995?discport=30301&discport=30302",
                "enode://ID@192.0.2.10:35995?discport=30301",
            ),
            (
                "enode://ID@192.0.2.10:35995?discport=&discport=30302",
                "enode://ID@192.0.2.10:35995",
            ),
            (
                "enode://ID@192.0.2.10:35995?foo=1",
                "enode://ID@192.0.2.10:35995",
            ),
            (
                "enode://ID@192.0.2.10:35995?foo=1&discport=5",
                "enode://ID@192.0.2.10:35995?discport=5",
            ),
            (
                "enode://ID@192.0.2.10:35995?discport=0",
                "enode://ID@192.0.2.10:35995?discport=0",
            ),
            (
                "enode://ID@192.0.2.10:35995?discport=%33",
                "enode://ID@192.0.2.10:35995?discport=3",
            ),
            (
                "enode://ID@192.0.2.10:35995?disc%70ort=5",
                "enode://ID@192.0.2.10:35995?discport=5",
            ),
            (
                "enode://ID@192.0.2.10:35995?DISCPORT=5",
                "enode://ID@192.0.2.10:35995",
            ),
            (
                "enode://ID@192.0.2.10:35995/extra",
                "enode://ID@192.0.2.10:35995",
            ),
            (
                "enode://ID@192.0.2.10:35995/extra?discport=5",
                "enode://ID@192.0.2.10:35995?discport=5",
            ),
            (
                "enode://ID@192.0.2.10:35995/a%20b",
                "enode://ID@192.0.2.10:35995",
            ),
            (
                "enode://ID@192.0.2.10:35995#frag",
                "enode://ID@192.0.2.10:35995",
            ),
            (
                "enode://ID@192.0.2.10:35995#frag?discport=5",
                "enode://ID@192.0.2.10:35995",
            ),
            (
                "enode://ID@192.0.2.10:35995?discport=5#frag",
                "enode://ID@192.0.2.10:35995?discport=5",
            ),
            (
                "enode://ID@192.0.2.10:35995?discport=5#f?g",
                "enode://ID@192.0.2.10:35995?discport=5",
            ),
            (
                "enode://ID@192.0.2.10:35995?",
                "enode://ID@192.0.2.10:35995",
            ),
            (
                "enode://ID@192.0.2.10:35995?&",
                "enode://ID@192.0.2.10:35995",
            ),
            (
                "enode://ID@192.0.2.10:35995?=5",
                "enode://ID@192.0.2.10:35995",
            ),
            (
                "enode://ID@192.0.2.10:35995?discport=5&",
                "enode://ID@192.0.2.10:35995?discport=5",
            ),
            (
                "enode://ID@192.0.2.10:35995? discport=5",
                "enode://ID@192.0.2.10:35995",
            ),
            (
                "enode://ID@192.0.2.10:35995#a\nb",
                "enode://ID@192.0.2.10:35995",
            ),
            (
                "enode://ID@192.0.2.10:35995/a b",
                "enode://ID@192.0.2.10:35995",
            ),
            (
                "enode://ID@192.0.2.10:35995#a b",
                "enode://ID@192.0.2.10:35995",
            ),
            (
                "enode://ID@192.0.2.10:35995?a=b c&discport=5",
                "enode://ID@192.0.2.10:35995?discport=5",
            ),
        ];
        for (url, want) in accepted {
            let got = parse_node(&fill(url)).map(|n| n.to_string());
            assert_eq!(got.ok(), Some(fill(want)), "{url:?}");
        }
        let rejected = [
            "enode://0xID00@192.0.2.10:35995",
            "enode://0x0xID@192.0.2.10:35995",
            "enode://OFF_CURVE@192.0.2.10:35995",
            "enode://ZERO@192.0.2.10:35995",
            "enode://X_IS_P@192.0.2.10:35995",
            "enode://xID@192.0.2.10:35995",
            "enode://ID:@192.0.2.10:35995",
            "enode://ID:secret@192.0.2.10:35995",
            "enode://@192.0.2.10:35995",
            "enode://192.0.2.10:35995",
            "http://ID@192.0.2.10:35995",
            "enode:ID@192.0.2.10:35995",
            "enode:///ID@192.0.2.10:35995",
            " enode://ID@192.0.2.10:35995",
            "enode://ID@[fe80::1%25eth0]:35995",
            "enode://ID@[fe80::1%eth0]:35995",
            "enode://ID@[192.0.2.1]:35995",
            "enode://ID@2001:db8::1:35995",
            "enode://ID@[2001:db8::1]",
            "enode://ID@[]:35995",
            "enode://ID@seed.zenon.network:35995",
            "enode://ID@:35995",
            "enode://ID@192.0.2.10",
            "enode://ID@192.0.2.10:",
            "enode://ID@192.0.2.10:65536",
            "enode://ID@192.0.2.10:+35995",
            "enode://ID@192.0.2.10:-1",
            "enode://ID@192.000.002.010:35995",
            "enode://ID@192.0.2.10:35995:1",
            "enode://ID@%31%39%32.0.2.10:35995",
            "enode://ID@192.0.2.10:3599%35",
            "enode://ID@192.0.2.10:35995?discport=65536",
            "enode://ID@192.0.2.10:35995?discport=+30301",
            "enode://ID@192.0.2.10:35995?foo=%zz&discport=5",
            "enode://ID@192.0.2.10:35995?foo;bar=1&discport=5",
            "enode://ID@192.0.2.10:35995?discport=5;a=1",
            "enode://ID@192.0.2.10:35995?discport=5&a;b",
            "enode://ID@192.0.2.10:35995/%zz",
            "enode://ID@192.0.2.10:35995#%zz",
            "enode://ID@192.0.2.10:35995?discport= 5",
            "enode://ID@192.0.2.10:35995\n",
            "enode://ID@192.0.2.10:35995?a=\x7f",
            "enode://ID@192.0.2.10:35995?discport=5?a",
            "enode://ID@192.0.2.10:35995\t",
        ];
        for url in rejected {
            assert!(parse_node(&fill(url)).is_err(), "{url:?}");
        }
    }

    /// The node logs them, so they are those of go-zenon-v1 `ParseEnode` run on the same strings.
    #[test]
    fn parse_node_errors_match_go_parse_enode() {
        let id = "79be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798\
                  483ada7726a3c4655da4fbfc0e1108a8fd17b448a68554199c47d08ffb10d4b8";
        let cases = [
            ("", r#"invalid scheme "" (want "enode")"#),
            ("nonsense", r#"invalid scheme "" (want "enode")"#),
            (
                "http://ID@192.0.2.10:35995",
                r#"invalid scheme "http" (want "enode")"#,
            ),
            ("enode://192.0.2.10:35995", "missing node ID"),
            (
                "enode://abcd@192.0.2.10:35995",
                "p2p: invalid node ID: expected 128 hex chars, got 4",
            ),
            (
                "enode://0xabcd@192.0.2.10:35995",
                "p2p: invalid node ID: expected 128 hex chars, got 6",
            ),
            (
                "enode://0x0xID@192.0.2.10:35995",
                "p2p: invalid node ID: expected 128 hex chars, got 132",
            ),
            (
                "enode://OFF_CURVE@192.0.2.10:35995",
                "p2p: invalid node ID: crypto: invalid secp256k1 public key",
            ),
            (
                "enode://ID:secret@192.0.2.10:35995",
                "unexpected password in userinfo",
            ),
            (
                "enode://ID@seed.zenon.network:35995",
                r#"host "seed.zenon.network" is not a literal IP address"#,
            ),
            (
                "enode://ID@:35995",
                r#"host "" is not a literal IP address"#,
            ),
            (
                "HTTP://ID@192.0.2.10:1",
                r#"invalid scheme "http" (want "enode")"#,
            ),
            ("Foo:bar", r#"invalid scheme "foo" (want "enode")"#),
            ("a/b:c", r#"invalid scheme "" (want "enode")"#),
            (
                " enode://ID@192.0.2.10:1",
                r#"parse " enode://ID@192.0.2.10:1": first path segment in URL cannot contain colon"#,
            ),
            (
                "1x://ID@192.0.2.10:1",
                r#"parse "1x://ID@192.0.2.10:1": first path segment in URL cannot contain colon"#,
            ),
            (
                "://ID@192.0.2.10:1",
                r#"parse "://ID@192.0.2.10:1": missing protocol scheme"#,
            ),
            ("enode:ID@192.0.2.10:1", "missing node ID"),
            ("enode:/ID@192.0.2.10:1", "missing node ID"),
            ("enode:", "missing node ID"),
            (
                "enode://ID@[fe80::1%25eth0]:35995",
                r#"IPv6 zone identifier not allowed in "fe80::1%eth0""#,
            ),
            (
                "enode://ID@192.0.2.10%25eth0:35995",
                r#"IPv6 zone identifier not allowed in "192.0.2.10%eth0""#,
            ),
            (
                "enode://ID@192.0.2.10:65536",
                r#"invalid TCP port "65536": strconv.ParseUint: parsing "65536": value out of range"#,
            ),
            (
                "enode://ID@[::1]:",
                r#"invalid TCP port "": strconv.ParseUint: parsing "": invalid syntax"#,
            ),
            (
                "enode://ID@192.0.2.10:1?discport=x",
                r#"invalid discport "x": strconv.ParseUint: parsing "x": invalid syntax"#,
            ),
        ];
        for (url, want) in cases {
            let url = url.replace("OFF_CURVE", &"01".repeat(64)).replace("ID", id);
            let err = parse_node(&url).unwrap_err().to_string();
            let want = want.replace("ID@", &format!("{id}@"));
            assert_eq!(err, format!("p2p: invalid enode URL: {want}"), "{url:?}");
        }
    }
}
