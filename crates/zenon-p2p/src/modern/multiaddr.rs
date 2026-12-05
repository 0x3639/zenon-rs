//! Binary and text libp2p multiaddrs (`multiformats/go-multiaddr`) plus the base58btc
//! (`bitcoin` alphabet) text form of PeerIds, replacing `rust-multiaddr` / `bs58`.
//!
//! Binary form: a sequence of `uvarint(code) || value`, where fixed-size values (`ip4` 4B,
//! `ip6` 16B, `tcp`/`udp` 2B big-endian) are raw and variable-size values (`dns*`, `ip6zone`,
//! `sni`, `p2p`) are `uvarint(len) || bytes`. Text form: `/<name>/<value>...`, with `p2p`
//! values in base58btc. Unknown protocol codes are rejected rather than skipped, matching
//! `go-multiaddr`'s `NewMultiaddrBytes`.

use std::fmt;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::str::FromStr;

use super::noise::ModernPeerId;

const CODE_IP4: u64 = 4;
const CODE_TCP: u64 = 6;
const CODE_IP6: u64 = 41;
const CODE_IP6ZONE: u64 = 42;
const CODE_DNS: u64 = 53;
const CODE_DNS4: u64 = 54;
const CODE_DNS6: u64 = 55;
const CODE_DNSADDR: u64 = 56;
const CODE_UDP: u64 = 273;
const CODE_WEBRTC_DIRECT: u64 = 280;
const CODE_P2P_CIRCUIT: u64 = 290;
const CODE_P2P: u64 = 421;
const CODE_TLS: u64 = 448;
const CODE_SNI: u64 = 449;
const CODE_NOISE: u64 = 454;
const CODE_QUIC: u64 = 460;
const CODE_QUIC_V1: u64 = 461;
const CODE_WEBTRANSPORT: u64 = 465;
const CODE_WS: u64 = 477;
const CODE_WSS: u64 = 478;
const CODE_HTTP: u64 = 480;

/// Maximum accepted length of a variable-size component (`dns*`, `ip6zone`, `sni`, `p2p`).
const MAX_VAR_COMPONENT_LEN: usize = 1024;

/// Error decoding or parsing a [`Multiaddr`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MultiaddrError(pub String);

impl fmt::Display for MultiaddrError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid multiaddr: {}", self.0)
    }
}

impl std::error::Error for MultiaddrError {}

fn err(msg: impl Into<String>) -> MultiaddrError {
    MultiaddrError(msg.into())
}

/// One multiaddr component.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Protocol {
    Ip4(Ipv4Addr),
    Ip6(Ipv6Addr),
    Ip6zone(String),
    Dns(String),
    Dns4(String),
    Dns6(String),
    Dnsaddr(String),
    Tcp(u16),
    Udp(u16),
    P2p(ModernPeerId),
    P2pCircuit,
    WebRtcDirect,
    Tls,
    Sni(String),
    Noise,
    Quic,
    QuicV1,
    WebTransport,
    Ws,
    Wss,
    Http,
}

impl Protocol {
    fn code(&self) -> u64 {
        match self {
            Self::Ip4(_) => CODE_IP4,
            Self::Ip6(_) => CODE_IP6,
            Self::Ip6zone(_) => CODE_IP6ZONE,
            Self::Dns(_) => CODE_DNS,
            Self::Dns4(_) => CODE_DNS4,
            Self::Dns6(_) => CODE_DNS6,
            Self::Dnsaddr(_) => CODE_DNSADDR,
            Self::Tcp(_) => CODE_TCP,
            Self::Udp(_) => CODE_UDP,
            Self::P2p(_) => CODE_P2P,
            Self::P2pCircuit => CODE_P2P_CIRCUIT,
            Self::WebRtcDirect => CODE_WEBRTC_DIRECT,
            Self::Tls => CODE_TLS,
            Self::Sni(_) => CODE_SNI,
            Self::Noise => CODE_NOISE,
            Self::Quic => CODE_QUIC,
            Self::QuicV1 => CODE_QUIC_V1,
            Self::WebTransport => CODE_WEBTRANSPORT,
            Self::Ws => CODE_WS,
            Self::Wss => CODE_WSS,
            Self::Http => CODE_HTTP,
        }
    }

    fn name(&self) -> &'static str {
        match self {
            Self::Ip4(_) => "ip4",
            Self::Ip6(_) => "ip6",
            Self::Ip6zone(_) => "ip6zone",
            Self::Dns(_) => "dns",
            Self::Dns4(_) => "dns4",
            Self::Dns6(_) => "dns6",
            Self::Dnsaddr(_) => "dnsaddr",
            Self::Tcp(_) => "tcp",
            Self::Udp(_) => "udp",
            Self::P2p(_) => "p2p",
            Self::P2pCircuit => "p2p-circuit",
            Self::WebRtcDirect => "webrtc-direct",
            Self::Tls => "tls",
            Self::Sni(_) => "sni",
            Self::Noise => "noise",
            Self::Quic => "quic",
            Self::QuicV1 => "quic-v1",
            Self::WebTransport => "webtransport",
            Self::Ws => "ws",
            Self::Wss => "wss",
            Self::Http => "http",
        }
    }

    fn write_bytes(&self, out: &mut Vec<u8>) {
        put_uvarint(self.code(), out);
        match self {
            Self::Ip4(ip) => out.extend_from_slice(&ip.octets()),
            Self::Ip6(ip) => out.extend_from_slice(&ip.octets()),
            Self::Tcp(port) | Self::Udp(port) => out.extend_from_slice(&port.to_be_bytes()),
            Self::Ip6zone(s)
            | Self::Dns(s)
            | Self::Dns4(s)
            | Self::Dns6(s)
            | Self::Dnsaddr(s)
            | Self::Sni(s) => {
                put_uvarint(s.len() as u64, out);
                out.extend_from_slice(s.as_bytes());
            }
            Self::P2p(pid) => {
                put_uvarint(pid.as_bytes().len() as u64, out);
                out.extend_from_slice(pid.as_bytes());
            }
            Self::P2pCircuit
            | Self::WebRtcDirect
            | Self::Tls
            | Self::Noise
            | Self::Quic
            | Self::QuicV1
            | Self::WebTransport
            | Self::Ws
            | Self::Wss
            | Self::Http => {}
        }
    }
}

impl fmt::Display for Protocol {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "/{}", self.name())?;
        match self {
            Self::Ip4(ip) => write!(f, "/{ip}"),
            Self::Ip6(ip) => write!(f, "/{ip}"),
            Self::Tcp(p) | Self::Udp(p) => write!(f, "/{p}"),
            Self::Ip6zone(s)
            | Self::Dns(s)
            | Self::Dns4(s)
            | Self::Dns6(s)
            | Self::Dnsaddr(s)
            | Self::Sni(s) => write!(f, "/{s}"),
            Self::P2p(pid) => write!(f, "/{pid}"),
            _ => Ok(()),
        }
    }
}

/// A libp2p multiaddr (ordered list of [`Protocol`] components).
#[derive(Clone, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Multiaddr(Vec<Protocol>);

impl Multiaddr {
    /// Returns an empty multiaddr.
    #[must_use]
    pub fn empty() -> Self {
        Self(Vec::new())
    }

    /// Iterates over the components (by value, mirroring `rust-multiaddr`'s `iter()`).
    pub fn iter(&self) -> impl Iterator<Item = Protocol> + '_ {
        self.0.iter().cloned()
    }

    /// Returns the components.
    #[must_use]
    pub fn protocols(&self) -> &[Protocol] {
        &self.0
    }

    /// Appends a component.
    pub fn push(&mut self, p: Protocol) {
        self.0.push(p);
    }

    /// Removes and returns the last component.
    pub fn pop(&mut self) -> Option<Protocol> {
        self.0.pop()
    }

    /// Returns a copy with `p` appended.
    #[must_use]
    pub fn with(mut self, p: Protocol) -> Self {
        self.0.push(p);
        self
    }

    /// Returns `true` when there are no components.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Returns the number of components.
    #[must_use]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Encodes the binary multiaddr form.
    #[must_use]
    pub fn to_vec(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(8 * self.0.len());
        for p in &self.0 {
            p.write_bytes(&mut out);
        }
        out
    }

    /// Decodes the binary multiaddr form.
    pub fn from_bytes(mut input: &[u8]) -> Result<Self, MultiaddrError> {
        let mut parts = Vec::new();
        while !input.is_empty() {
            let code = take_uvarint(&mut input)?;
            let p = match code {
                CODE_IP4 => {
                    let b = take_fixed(&mut input, 4)?;
                    Protocol::Ip4(Ipv4Addr::new(b[0], b[1], b[2], b[3]))
                }
                CODE_IP6 => {
                    let b = take_fixed(&mut input, 16)?;
                    let mut o = [0u8; 16];
                    o.copy_from_slice(b);
                    Protocol::Ip6(Ipv6Addr::from(o))
                }
                CODE_TCP => {
                    let b = take_fixed(&mut input, 2)?;
                    Protocol::Tcp(u16::from_be_bytes([b[0], b[1]]))
                }
                CODE_UDP => {
                    let b = take_fixed(&mut input, 2)?;
                    Protocol::Udp(u16::from_be_bytes([b[0], b[1]]))
                }
                CODE_IP6ZONE => Protocol::Ip6zone(take_string(&mut input)?),
                CODE_DNS => Protocol::Dns(take_string(&mut input)?),
                CODE_DNS4 => Protocol::Dns4(take_string(&mut input)?),
                CODE_DNS6 => Protocol::Dns6(take_string(&mut input)?),
                CODE_DNSADDR => Protocol::Dnsaddr(take_string(&mut input)?),
                CODE_SNI => Protocol::Sni(take_string(&mut input)?),
                CODE_P2P => {
                    let raw = take_var(&mut input)?;
                    let pid = ModernPeerId::from_bytes(raw.to_vec())
                        .map_err(|e| err(format!("p2p component: {e}")))?;
                    Protocol::P2p(pid)
                }
                CODE_P2P_CIRCUIT => Protocol::P2pCircuit,
                CODE_WEBRTC_DIRECT => Protocol::WebRtcDirect,
                CODE_TLS => Protocol::Tls,
                CODE_NOISE => Protocol::Noise,
                CODE_QUIC => Protocol::Quic,
                CODE_QUIC_V1 => Protocol::QuicV1,
                CODE_WEBTRANSPORT => Protocol::WebTransport,
                CODE_WS => Protocol::Ws,
                CODE_WSS => Protocol::Wss,
                CODE_HTTP => Protocol::Http,
                other => return Err(err(format!("unsupported protocol code {other}"))),
            };
            parts.push(p);
        }
        Ok(Self(parts))
    }
}

impl fmt::Display for Multiaddr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for p in &self.0 {
            write!(f, "{p}")?;
        }
        Ok(())
    }
}

impl fmt::Debug for Multiaddr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self}")
    }
}

impl FromStr for Multiaddr {
    type Err = MultiaddrError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let Some(rest) = s.strip_prefix('/') else {
            return Err(err(format!("{s:?} must begin with '/'")));
        };
        let mut parts = Vec::new();
        let mut it = rest.split('/');
        while let Some(name) = it.next() {
            if name.is_empty() {
                // Tolerate a single trailing slash only.
                if it.next().is_none() && !parts.is_empty() {
                    break;
                }
                return Err(err(format!("{s:?} has an empty component")));
            }
            let mut value = |what: &str| -> Result<&str, MultiaddrError> {
                it.next()
                    .filter(|v| !v.is_empty())
                    .ok_or_else(|| err(format!("{s:?}: missing {what} value")))
            };
            let p = match name {
                "ip4" => Protocol::Ip4(
                    value("ip4")?
                        .parse()
                        .map_err(|_| err(format!("{s:?}: bad ip4")))?,
                ),
                "ip6" => Protocol::Ip6(
                    value("ip6")?
                        .parse()
                        .map_err(|_| err(format!("{s:?}: bad ip6")))?,
                ),
                "tcp" => Protocol::Tcp(
                    value("tcp")?
                        .parse()
                        .map_err(|_| err(format!("{s:?}: bad tcp port")))?,
                ),
                "udp" => Protocol::Udp(
                    value("udp")?
                        .parse()
                        .map_err(|_| err(format!("{s:?}: bad udp port")))?,
                ),
                "ip6zone" => Protocol::Ip6zone(value("ip6zone")?.to_owned()),
                "dns" => Protocol::Dns(value("dns")?.to_owned()),
                "dns4" => Protocol::Dns4(value("dns4")?.to_owned()),
                "dns6" => Protocol::Dns6(value("dns6")?.to_owned()),
                "dnsaddr" => Protocol::Dnsaddr(value("dnsaddr")?.to_owned()),
                "sni" => Protocol::Sni(value("sni")?.to_owned()),
                "p2p" | "ipfs" => Protocol::P2p(
                    value("p2p")?
                        .parse::<ModernPeerId>()
                        .map_err(|e| err(format!("{s:?}: {e}")))?,
                ),
                "p2p-circuit" => Protocol::P2pCircuit,
                "webrtc-direct" => Protocol::WebRtcDirect,
                "tls" => Protocol::Tls,
                "noise" => Protocol::Noise,
                "quic" => Protocol::Quic,
                "quic-v1" => Protocol::QuicV1,
                "webtransport" => Protocol::WebTransport,
                "ws" => Protocol::Ws,
                "wss" => Protocol::Wss,
                "http" => Protocol::Http,
                other => return Err(err(format!("{s:?}: unknown protocol {other:?}"))),
            };
            parts.push(p);
        }
        if parts.is_empty() {
            return Err(err(format!("{s:?} is empty")));
        }
        Ok(Self(parts))
    }
}

fn put_uvarint(mut v: u64, out: &mut Vec<u8>) {
    while v >= 0x80 {
        out.push((v as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

fn take_uvarint(input: &mut &[u8]) -> Result<u64, MultiaddrError> {
    let mut x = 0u64;
    let mut shift = 0u32;
    for i in 0..10 {
        let Some(&b) = input.get(i) else {
            return Err(err("truncated varint"));
        };
        if i == 9 && b > 1 {
            return Err(err("varint overflow"));
        }
        x |= u64::from(b & 0x7f) << shift;
        if b < 0x80 {
            if i > 0 && b == 0 {
                return Err(err("non-minimal varint"));
            }
            *input = &input[i + 1..];
            return Ok(x);
        }
        shift += 7;
    }
    Err(err("varint overflow"))
}

fn take_fixed<'a>(input: &mut &'a [u8], n: usize) -> Result<&'a [u8], MultiaddrError> {
    if input.len() < n {
        return Err(err("truncated component"));
    }
    let (head, tail) = input.split_at(n);
    *input = tail;
    Ok(head)
}

fn take_var<'a>(input: &mut &'a [u8]) -> Result<&'a [u8], MultiaddrError> {
    let len = take_uvarint(input)?;
    let len = usize::try_from(len).map_err(|_| err("component too long"))?;
    if len > MAX_VAR_COMPONENT_LEN {
        return Err(err("component too long"));
    }
    take_fixed(input, len)
}

fn take_string(input: &mut &[u8]) -> Result<String, MultiaddrError> {
    let raw = take_var(input)?;
    let s = std::str::from_utf8(raw).map_err(|_| err("component is not UTF-8"))?;
    if s.is_empty() || s.contains('/') {
        return Err(err("invalid string component"));
    }
    Ok(s.to_owned())
}

// ---------------------------------------------------------------------------
// base58btc (Bitcoin alphabet), the libp2p PeerId text encoding
// ---------------------------------------------------------------------------

const B58_ALPHABET: &[u8; 58] = b"123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz";

/// Encodes `input` in base58btc.
#[must_use]
pub fn base58_encode(input: &[u8]) -> String {
    let zeros = input.iter().take_while(|&&b| b == 0).count();
    // log(256)/log(58) ~ 1.366
    let mut digits: Vec<u8> = Vec::with_capacity(input.len() * 138 / 100 + 1);
    for &byte in &input[zeros..] {
        let mut carry = u32::from(byte);
        for d in digits.iter_mut() {
            carry += u32::from(*d) << 8;
            *d = (carry % 58) as u8;
            carry /= 58;
        }
        while carry > 0 {
            digits.push((carry % 58) as u8);
            carry /= 58;
        }
    }
    let mut out = String::with_capacity(zeros + digits.len());
    for _ in 0..zeros {
        out.push('1');
    }
    for &d in digits.iter().rev() {
        out.push(B58_ALPHABET[d as usize] as char);
    }
    out
}

/// Decodes a base58btc string.
pub fn base58_decode(input: &str) -> Result<Vec<u8>, MultiaddrError> {
    if input.is_empty() {
        return Err(err("empty base58 string"));
    }
    if input.len() > 256 {
        return Err(err("base58 string too long"));
    }
    let zeros = input.bytes().take_while(|&b| b == b'1').count();
    let mut bytes: Vec<u8> = Vec::with_capacity(input.len());
    for c in input.bytes().skip(zeros) {
        let Some(val) = B58_ALPHABET.iter().position(|&a| a == c) else {
            return Err(err(format!("invalid base58 character {:?}", c as char)));
        };
        let mut carry = val as u32;
        for b in bytes.iter_mut() {
            carry += u32::from(*b) * 58;
            *b = (carry & 0xff) as u8;
            carry >>= 8;
        }
        while carry > 0 {
            bytes.push((carry & 0xff) as u8);
            carry >>= 8;
        }
    }
    let mut out = vec![0u8; zeros];
    out.extend(bytes.iter().rev());
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modern::noise::ModernIdentity;

    #[test]
    fn base58_matches_bitcoin_vectors() {
        // Vectors from the Bitcoin Core `base58_encode_decode.json` suite.
        let cases: [(&[u8], &str); 8] = [
            (b"", ""),
            (&[0x61], "2g"),
            (&[0x62, 0x62, 0x62], "a3gV"),
            (&[0x63, 0x63, 0x63], "aPEr"),
            (
                &[
                    0x00, 0xeb, 0x15, 0x23, 0x1d, 0xfc, 0xeb, 0x60, 0x92, 0x58, 0x86, 0xb6, 0x7d,
                    0x06, 0x52, 0x99, 0x92, 0x59, 0x15, 0xae, 0xb1, 0x72, 0xc0, 0x66, 0x47,
                ],
                "1NS17iag9jJgTHD1VXjvLCEnZuQ3rJDE9L",
            ),
            (&[0x51, 0x6b, 0x6f, 0xcd, 0x0f], "ABnLTmg"),
            (&[0x00, 0x00, 0x00, 0x28, 0x7f, 0xb4, 0xcd], "111233QC4"),
            (&[0x00, 0x00, 0x00, 0x00], "1111"),
        ];
        for (raw, text) in cases {
            assert_eq!(base58_encode(raw), text);
            if !text.is_empty() {
                assert_eq!(base58_decode(text).unwrap(), raw);
            }
        }
        assert!(base58_decode("0OIl").is_err());
        assert!(base58_decode("").is_err());
    }

    #[test]
    fn peer_id_text_roundtrip_and_known_secp256k1_prefix() {
        let id = ModernIdentity::generate_secp256k1().unwrap().peer_id();
        let text = id.to_string();
        assert!(
            text.starts_with("16Uiu2"),
            "secp256k1 PeerIds start 16Uiu2: {text}"
        );
        assert_eq!(text.parse::<ModernPeerId>().unwrap(), id);

        let ed = ModernIdentity::generate_ed25519().unwrap().peer_id();
        assert!(ed.to_string().starts_with("12D3KooW"), "{ed}");
        assert_eq!(ed.to_string().parse::<ModernPeerId>().unwrap(), ed);
    }

    #[test]
    fn multiaddr_text_and_binary_roundtrip() {
        for text in [
            "/ip4/172.30.0.10/tcp/35995/p2p/16Uiu2HAmRe2RazMPxYEV1A8Vs7LbVfNVMqBdiw7zgSkBLB3E2vQv",
            "/ip6/::1/tcp/35995",
            "/ip6/::ffff:198.51.100.7/tcp/51234",
            "/dns4/node.example.org/tcp/35995",
            "/dns6/node.example.org/tcp/35995",
            "/dns/node.example.org/tcp/35995",
            "/ip6zone/eth0/ip6/fe80::1/tcp/1",
            "/ip4/1.2.3.4/udp/4001/quic-v1",
            "/ip4/1.2.3.4/tcp/4001/p2p/12D3KooWD3eckifWpRn9wQpMG9R9hX3sD158z7EqHWmweQAJU5SA/p2p-circuit",
        ] {
            let ma: Multiaddr = text.parse().unwrap();
            assert_eq!(ma.to_string(), text);
            assert_eq!(Multiaddr::from_bytes(&ma.to_vec()).unwrap(), ma);
        }
        // Binary form matches `encode_tcp_multiaddr` (`/ip4/<4B>/tcp/<2B>`).
        let ma: Multiaddr = "/ip4/127.0.0.1/tcp/35995".parse().unwrap();
        assert_eq!(
            ma.to_vec(),
            crate::modern::protocols::encode_tcp_multiaddr("127.0.0.1:35995".parse().unwrap())
        );
        for bad in [
            "",
            "ip4/1.2.3.4",
            "/ip4/1.2.3",
            "/ip4/1.2.3.4/tcp",
            "/ip4/1.2.3.4/tcp/70000",
            "/foo/1",
            "/p2p/notbase58!",
        ] {
            assert!(bad.parse::<Multiaddr>().is_err(), "{bad}");
        }
        // Unknown binary codes and truncated values are rejected.
        assert!(Multiaddr::from_bytes(&[0x04, 1, 2, 3]).is_err());
        assert!(Multiaddr::from_bytes(&[0x7f]).is_err());
    }
}
