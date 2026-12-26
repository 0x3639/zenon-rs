//! The addresses the backend listens on, dials and tells others.

use super::*;

/// The results of go-zenon-v1 `listenAddrToMultiaddr` (libp2p/server.go).
#[test]
fn a_listen_address_is_read_like_go_zenon_v1_reads_it() {
    for (addr, want) in [
        ("127.0.0.1:35995", "/ip4/127.0.0.1/tcp/35995"),
        ("127.0.0.1:035995", "/ip4/127.0.0.1/tcp/35995"),
        ("[127.0.0.1]:35995", "/ip4/127.0.0.1/tcp/35995"),
        (":35995", "/ip4/0.0.0.0/tcp/35995"),
        ("0.0.0.0:35995", "/ip4/0.0.0.0/tcp/35995"),
        ("[::]:35995", "/ip6/::/tcp/35995"),
        ("[::1]:35995", "/ip6/::1/tcp/35995"),
    ] {
        let got = parse_listen_addr(addr).map(|ma| ma.to_string());
        assert_eq!(got.as_deref().ok(), Some(want), "{addr:?}");
    }
    for addr in [
        "127.0.0.1:+35995",
        "127.0.0.1:",
        "127.0.0.1:65536",
        "127.0.0.1",
        "localhost:35995",
        "::1:35995",
        "[fe80::1%lo0]:35995",
    ] {
        assert!(parse_listen_addr(addr).is_err(), "{addr:?}");
    }
}
