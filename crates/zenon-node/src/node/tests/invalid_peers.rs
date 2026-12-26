//! A node starts without the invalid entries of its peer lists. The expected log lines are those
//! of go-zenon-v1 (`legacy/server.go`, `libp2p/server.go`), run with the same entries.

use std::net::TcpListener;
use std::time::Instant;

use k256::ecdsa::SigningKey;
use zenon_common::logs::{with_logger, ChannelLogger, Level, SaveLogs};
use zenon_common::time::RealClock;
use zenon_p2p::config::generate_key;
use zenon_p2p::discover::privkey_id;
use zenon_p2p::modern::backend::peer_id_from_ecdsa;

use super::*;
use crate::node::config::NetConfig;

/// A peer that only takes note of dials.
struct Listed {
    key: SigningKey,
    listener: TcpListener,
}

impl Listed {
    fn new() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let key = generate_key();
        Self { key, listener }
    }

    fn enode_at(&self, host: &str) -> String {
        let port = self.listener.local_addr().unwrap().port();
        format!("enode://{}@{host}:{port}", privkey_id(&self.key))
    }

    fn multiaddr(&self) -> String {
        let port = self.listener.local_addr().unwrap().port();
        let id = peer_id_from_ecdsa(&self.key);
        format!("/ip4/127.0.0.1/tcp/{port}/p2p/{id}")
    }

    async fn wait_for_dial(&self) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while self.listener.accept().is_err() {
            assert!(Instant::now() < deadline, "the valid entry is not dialed");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

/// Starts and stops a node, which has to dial `listed` if there is one. Returns what it logs about
/// invalid entries, without time and level.
fn run_node(
    backend: &str,
    seeders: &[&str],
    bootstrap_peers: &[&str],
    listed: Option<&Listed>,
) -> Vec<String> {
    let owned = |list: &[&str]| list.iter().map(|s| (*s).to_owned()).collect();
    let dir = scratch_dir();
    let mut cfg = default_node_config();
    cfg.data_path = dir.path().to_string_lossy().into_owned();
    cfg.wallet_path = dir.path().join("wallet").to_string_lossy().into_owned();
    // Smaller than the embedded one.
    cfg.genesis_file = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../zenon-genesis/tests/fixtures/devnet_genesis.json"
    )
    .to_owned();
    cfg.rpc = RPCConfig::default();
    let port_probe = TcpListener::bind("127.0.0.1:0").unwrap();
    cfg.net = NetConfig {
        listen_host: "127.0.0.1".to_owned(),
        listen_port: i64::from(port_probe.local_addr().unwrap().port()),
        p2p_backend: backend.to_owned(),
        seeders: owned(seeders),
        bootstrap_peers: owned(bootstrap_peers),
        ..cfg.net
    };
    drop(port_probe);

    let saved = SaveLogs::new(Arc::new(RealClock));
    let logger =
        ChannelLogger::with_sink(Level::WARN, Arc::new(RealClock), Arc::new(saved.clone()));
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    with_logger(Arc::clone(&logger), || {
        runtime.block_on(async {
            let node = Node::new(cfg).unwrap();
            node.start().await.unwrap();
            if let Some(listed) = listed {
                listed.wait_for_dial().await;
            }
            node.stop().await.unwrap();
        });
    });
    logger.flush();
    let lines = saved.contents();
    let about_entries = lines.lines().filter(|line| line.contains("p2p: "));
    about_entries
        .map(|line| line[line.find("msg=").unwrap()..].to_owned())
        .collect()
}

#[test]
fn a_node_starts_without_the_invalid_seeders() {
    let listed = Listed::new();
    let (named, valid) = (listed.enode_at("localhost"), listed.enode_at("127.0.0.1"));
    let not_enode = r#"invalid scheme \"\" (want \"enode\")"#;
    let not_an_ip = r#"host \"localhost\" is not a literal IP address"#;
    let expected = [
        (r#""""#, not_enode),
        (&named, not_an_ip),
        ("nonsense", not_enode),
    ]
    .map(|(raw, err)| {
        let err = format!("p2p: invalid enode URL: {err}");
        format!(r#"msg="legacy p2p: ignoring invalid seeder" raw={raw} err="{err}""#)
    });
    let invalid = ["", &named, "nonsense"];
    assert_eq!(run_node("legacy", &invalid, &[], None), expected);
    let with_valid = ["", &named, "nonsense", &valid];
    let logged = run_node("auto", &with_valid, &["nonsense"], Some(&listed));
    assert_eq!(logged, expected);
}

#[test]
fn a_node_starts_without_the_invalid_bootstrap_peers() {
    let listed = Listed::new();
    let (enode, valid) = (listed.enode_at("127.0.0.1"), listed.multiaddr());
    let not_an_addr = r#"failed to parse multiaddr \"nonsense\": must begin with /"#;
    let no_peer = "/ip4/127.0.0.1/tcp/1";
    let ignored = |addr: &str, err: &str| {
        format!(r#"msg="libp2p: ignoring invalid bootstrap multiaddr" addr={addr} err="{err}""#)
    };
    let expected = [
        ignored("nonsense", not_an_addr),
        ignored(no_peer, "invalid p2p multiaddr"),
        format!(r#"msg="libp2p: skipping legacy enode bootstrap entry" addr={enode}"#),
    ];
    let invalid = ["", " ", " nonsense", no_peer, &enode];
    assert_eq!(run_node("libp2p", &["nonsense"], &invalid, None), expected);
    let with_valid = [&invalid[..], &[&valid]].concat();
    let logged = run_node("libp2p", &[], &with_valid, Some(&listed));
    assert_eq!(logged, expected);
}
