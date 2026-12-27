//! Reads the config file: the JSON part of go-zenon-v1 `node.OverlayConfigJSON`
//! (`internal/node/config.go`), with the rules of Go's `encoding/json`
//! ([`zenon_common::go_unmarshal`]).

use std::collections::BTreeMap;

use zenon_common::go_fmt::go_trim_space;
use zenon_common::go_json::GoSliceBuf;
use zenon_common::go_unmarshal::{check_depth, Decoded, JsonError, Slice, Unmarshal};

use crate::node::config::{Config, NetConfig, ProducerConfig, RPCConfig};
use crate::node::defaults::DEFAULT_HTTP_VIRTUAL_HOST;

/// go-zenon-v1 `maxConfigJSONDepth`.
const MAX_DEPTH: usize = 32;

/// Sets what `file` has on top of `cfg`. A value of the wrong type is an error, but the ones after
/// it are still set.
pub(crate) fn decode_config(cfg: &mut Config, file: &[u8]) -> Result<(), JsonError> {
    let file = go_trim_space(file);
    if file.is_empty() {
        return Err("empty config JSON".into());
    }
    let value = check_depth(file, MAX_DEPTH)?;
    if value.first() != Some(&b'{') {
        return Err("config JSON must be an object".into());
    }
    let mut lists = Lists::default();
    Unmarshal::run(value, cfg, |d, raw, cfg| config(d, raw, cfg, &mut lists))
}

/// The lists that were decoded so far by the name of their field. A key can be there more than
/// once, and each time Go decodes over the elements that the slice had before.
#[derive(Default)]
struct Lists(BTreeMap<&'static str, Slice<String>>);

impl Lists {
    fn decode(
        &mut self,
        d: &mut Unmarshal,
        field: &'static str,
        raw: &[u8],
        dst: &mut Vec<String>,
    ) -> Decoded {
        let list = self
            .0
            .entry(field)
            .or_insert_with(|| Some(std::mem::take(dst).into()));
        d.strings(raw, list)?;
        let elements = list.clone().map(GoSliceBuf::into_vec).unwrap_or_default();
        *dst = elements.into_iter().flatten().collect();
        Ok(())
    }
}

fn config(d: &mut Unmarshal, raw: &[u8], cfg: &mut Config, lists: &mut Lists) -> Decoded {
    const FIELDS: [&str; 11] = [
        "DataPath",
        "WalletPath",
        "GenesisFile",
        "Name",
        "LogLevel",
        "PlasmaProfile",
        "SharedCacheBytes",
        "HotCacheBytes",
        "Producer",
        "RPC",
        "Net",
    ];
    d.fields(
        raw,
        "Config",
        "node.Config",
        &FIELDS,
        |d, field, raw| match field {
            "DataPath" => d.string(raw, &mut cfg.data_path),
            "WalletPath" => d.string(raw, &mut cfg.wallet_path),
            "GenesisFile" => d.string(raw, &mut cfg.genesis_file),
            "Name" => d.string(raw, &mut cfg.name),
            "LogLevel" => d.string(raw, &mut cfg.log_level),
            "PlasmaProfile" => d.string(raw, &mut cfg.plasma_profile),
            "SharedCacheBytes" => d.integer(raw, &mut cfg.shared_cache_bytes, "int64"),
            "HotCacheBytes" => d.integer(raw, &mut cfg.hot_cache_bytes, "int64"),
            "Producer" => d.pointer(raw, &mut cfg.producer, producer),
            "RPC" => rpc(d, raw, &mut cfg.rpc, lists),
            _ => net(d, raw, &mut cfg.net, lists),
        },
    )
}

fn producer(d: &mut Unmarshal, raw: &[u8], cfg: &mut ProducerConfig) -> Decoded {
    const NAME: &str = "ProducerConfig";
    const TYPE: &str = "node.ProducerConfig";
    let fields = ["Address", "Index", "KeyFilePath", "Password"];
    d.fields(raw, NAME, TYPE, &fields, |d, field, raw| match field {
        "Address" => d.string(raw, &mut cfg.address),
        "Index" => d.integer(raw, &mut cfg.index, "uint32"),
        "KeyFilePath" => d.string(raw, &mut cfg.key_file_path),
        _ => d.string(raw, &mut cfg.password),
    })
}

fn rpc(d: &mut Unmarshal, raw: &[u8], cfg: &mut RPCConfig, lists: &mut Lists) -> Decoded {
    const NAME: &str = "RPCConfig";
    const TYPE: &str = "node.RPCConfig";
    const FIELDS: [&str; 17] = [
        "EnableHTTP",
        "EnableWS",
        "HTTPHost",
        "HTTPPort",
        "WSHost",
        "WSPort",
        "Endpoints",
        "HTTPVirtualHosts",
        "HTTPCors",
        "WSOrigins",
        "MaxSubscriptionsPerConn",
        "MaxSubscriptions",
        "MaxWSConnectionsPerIP",
        "MaxConcurrentHTTPRequests",
        "MaxConcurrentWSRequests",
        "MaxHTTPConnections",
        "MaxWSConnections",
    ];
    d.fields(raw, NAME, TYPE, &FIELDS, |d, field, raw| match field {
        "EnableHTTP" => d.boolean(raw, &mut cfg.enable_http),
        "EnableWS" => d.boolean(raw, &mut cfg.enable_ws),
        "HTTPHost" => d.string(raw, &mut cfg.http_host),
        "HTTPPort" => d.integer(raw, &mut cfg.http_port, "int"),
        "WSHost" => d.string(raw, &mut cfg.ws_host),
        "WSPort" => d.integer(raw, &mut cfg.ws_port, "int"),
        "Endpoints" => lists.decode(d, field, raw, &mut cfg.endpoints),
        "HTTPVirtualHosts" => {
            lists.decode(d, field, raw, &mut cfg.http_virtual_hosts)?;
            // A list that is not set is the default one, an empty list is empty.
            if lists.0.get(field).is_some_and(Option::is_none) {
                cfg.http_virtual_hosts = vec![DEFAULT_HTTP_VIRTUAL_HOST.into()];
            }
            Ok(())
        }
        "HTTPCors" => lists.decode(d, field, raw, &mut cfg.http_cors),
        "WSOrigins" => lists.decode(d, field, raw, &mut cfg.ws_origins),
        "MaxSubscriptionsPerConn" => d.integer(raw, &mut cfg.max_subscriptions_per_conn, "int"),
        "MaxSubscriptions" => d.integer(raw, &mut cfg.max_subscriptions, "int"),
        "MaxWSConnectionsPerIP" => d.integer(raw, &mut cfg.max_ws_connections_per_ip, "int"),
        "MaxConcurrentHTTPRequests" => d.integer(raw, &mut cfg.max_concurrent_http_requests, "int"),
        // There is no such limit here, but the file has to be right.
        "MaxConcurrentWSRequests" => d.integer(raw, &mut 0i64, "int"),
        "MaxHTTPConnections" => d.integer(raw, &mut cfg.max_http_connections, "int"),
        _ => d.integer(raw, &mut cfg.max_ws_connections, "int"),
    })
}

fn net(d: &mut Unmarshal, raw: &[u8], cfg: &mut NetConfig, lists: &mut Lists) -> Decoded {
    const NAME: &str = "NetConfig";
    const TYPE: &str = "node.NetConfig";
    const FIELDS: [&str; 11] = [
        "ListenHost",
        "ListenPort",
        "P2PBackend",
        "MinPeers",
        "MinConnectedPeers",
        "MaxPeers",
        "MaxPendingPeers",
        "Seeders",
        "BootstrapPeers",
        "NATPortMap",
        "PeerstoreDir",
    ];
    d.fields(raw, NAME, TYPE, &FIELDS, |d, field, raw| match field {
        "ListenHost" => d.string(raw, &mut cfg.listen_host),
        "ListenPort" => d.integer(raw, &mut cfg.listen_port, "int"),
        "P2PBackend" => d.string(raw, &mut cfg.p2p_backend),
        "MinPeers" => d.integer(raw, &mut cfg.min_peers, "int"),
        "MinConnectedPeers" => d.integer(raw, &mut cfg.min_connected_peers, "int"),
        "MaxPeers" => d.integer(raw, &mut cfg.max_peers, "int"),
        "MaxPendingPeers" => d.integer(raw, &mut cfg.max_pending_peers, "int"),
        "Seeders" => lists.decode(d, field, raw, &mut cfg.seeders),
        "BootstrapPeers" => lists.decode(d, field, raw, &mut cfg.bootstrap_peers),
        "NATPortMap" => d.boolean(raw, &mut cfg.nat_port_map),
        _ => d.pointer(raw, &mut cfg.peerstore_dir, Unmarshal::string),
    })
}

#[cfg(test)]
mod tests {
    use zenon_common::go_fs::go_filepath_clean;

    use crate::node::defaults::{default_node_config, DEFAULT_HTTP_VIRTUAL_HOST};

    #[test]
    fn test_lowercase_config_json_honors_every_key_like_go() {
        let raw = br#"{
            "datapath": "/tmp/znn-lower",
            "walletpath": "/tmp/znn-wallet",
            "genesisfile": "/nonexistent",
            "name": "lower",
            "loglevel": "debug",
            "plasmaprofile": "Flat",
            "producer": {"address": "z1qq", "index": 2, "keyfilepath": "/k", "password": "pw"},
            "rpc": {"httpport": 41555, "enablews": false, "wsorigins": ["*"], "maxwsconnections": 9},
            "net": {"listenport": 41556, "maxpeers": 7, "natportmap": true, "peerstoredir": ""}
        }"#;
        let mut cfg = default_node_config();
        let defaults = default_node_config();
        cfg.apply_json_overlay(raw).unwrap();
        assert_eq!(cfg.data_path, go_filepath_clean("/tmp/znn-lower"));
        assert_eq!(cfg.wallet_path, go_filepath_clean("/tmp/znn-wallet"));
        assert_eq!(cfg.genesis_file, go_filepath_clean("/nonexistent"));
        assert_eq!(cfg.name, "lower");
        assert_eq!(cfg.log_level, "debug");
        assert_eq!(cfg.plasma_profile, "Flat");
        let p = cfg.producer.as_ref().unwrap();
        assert_eq!(p.address, "z1qq");
        assert_eq!(p.index, 2);
        assert_eq!(p.key_file_path, go_filepath_clean("/k"));
        assert_eq!(p.password.expose(), "pw");
        assert_eq!(cfg.rpc.http_port, 41555);
        assert!(!cfg.rpc.enable_ws);
        assert_eq!(cfg.rpc.ws_origins, vec!["*"]);
        assert_eq!(cfg.rpc.max_ws_connections, 9);
        // Nested sections merge: untouched RPC/Net fields keep their defaults.
        assert_eq!(cfg.rpc.http_host, defaults.rpc.http_host);
        assert_eq!(cfg.rpc.ws_port, defaults.rpc.ws_port);
        assert_eq!(cfg.net.listen_host, defaults.net.listen_host);
        assert_eq!(cfg.net.seeders, defaults.net.seeders);
        assert_eq!(cfg.net.listen_port, 41556);
        assert_eq!(cfg.net.max_peers, 7);
        assert!(cfg.net.nat_port_map);
        assert_eq!(cfg.net.peerstore_dir.as_deref(), Some(""));
    }

    #[test]
    fn test_coordinator_m1_example_overlay() {
        let raw = br#"{"datapath":"/tmp/x","genesisfile":"/nonexistent","rpc":{"httpport":41555},"net":{"listenport":41556,"maxpeers":7}}"#;
        let mut cfg = default_node_config();
        cfg.apply_json_overlay(raw).unwrap();
        assert_eq!(cfg.data_path, go_filepath_clean("/tmp/x"));
        assert_eq!(cfg.genesis_file, go_filepath_clean("/nonexistent"));
        assert_eq!(cfg.rpc.http_port, 41555);
        assert_eq!(cfg.net.listen_port, 41556);
        assert_eq!(cfg.net.max_peers, 7);
    }

    #[test]
    fn test_mixed_case_duplicates_last_in_document_order_wins() {
        let mut cfg = default_node_config();
        cfg.apply_json_overlay(
            br#"{"name":"first","NAME":"second","Name":"third","nAmE":"fourth"}"#,
        )
        .unwrap();
        assert_eq!(cfg.name, "fourth");

        let mut cfg = default_node_config();
        cfg.apply_json_overlay(br#"{"Name":"exact","name":"folded"}"#)
            .unwrap();
        assert_eq!(cfg.name, "folded");

        let mut cfg = default_node_config();
        cfg.apply_json_overlay(br#"{"rpc":{"HTTPPort":1},"RPC":{"httpport":2}}"#)
            .unwrap();
        assert_eq!(cfg.rpc.http_port, 2);
    }

    #[test]
    fn test_unicode_simple_fold_keys() {
        let mut cfg = default_node_config();
        cfg.apply_json_overlay(
            "{\"Net\":{\"\u{017F}eeders\":[\"a\"]},\"Producer\":{\"\u{212A}eyFilePath\":\"/kf\"}}"
                .as_bytes(),
        )
        .unwrap();
        assert_eq!(cfg.net.seeders, vec!["a"]);
        assert_eq!(
            cfg.producer.unwrap().key_file_path,
            go_filepath_clean("/kf")
        );
    }

    #[test]
    fn test_type_error_still_applies_other_fields_and_reports_first() {
        let mut cfg = default_node_config();
        let err = cfg
            .apply_json_overlay(
                br#"{"Name":5,"rpc":{"httpport":"x","wsport":1234},"LogLevel":"warn"}"#,
            )
            .unwrap_err();
        assert!(err.to_string().contains("Config.Name"), "{err}");
        assert_eq!(cfg.rpc.ws_port, 1234);
        assert_eq!(cfg.log_level, "warn");
    }

    /// A list that is null is the default one, also when the file has an error after it.
    #[test]
    fn test_virtual_hosts_that_are_null_stay_the_default() {
        for (rpc, want) in [
            (
                r#"{"HTTPVirtualHosts":null}"#,
                &[DEFAULT_HTTP_VIRTUAL_HOST][..],
            ),
            (
                r#"{"HTTPVirtualHosts":null,"httpvirtualhosts":5}"#,
                &[DEFAULT_HTTP_VIRTUAL_HOST],
            ),
            (r#"{"HTTPVirtualHosts":[],"httpvirtualhosts":5}"#, &[]),
            (r#"{"HTTPVirtualHosts":["a"],"httpvirtualhosts":5}"#, &["a"]),
        ] {
            let mut cfg = default_node_config();
            let read = cfg.apply_json_overlay(format!(r#"{{"RPC":{rpc}}}"#).as_bytes());
            assert_eq!(read.is_err(), rpc.contains('5'), "{rpc}");
            assert_eq!(cfg.rpc.http_virtual_hosts, want, "{rpc}");
        }
    }

    #[test]
    fn test_go_int_fields_accept_full_64_bit_range() {
        let mut cfg = default_node_config();
        cfg.apply_json_overlay(
            br#"{"Net":{"MaxPeers":3000000000,"MaxPendingPeers":4294967296},"RPC":{"MaxHTTPConnections":9223372036854775807}}"#,
        )
        .unwrap();
        assert_eq!(cfg.net.max_peers, 3_000_000_000);
        assert_eq!(cfg.net.max_pending_peers, 4_294_967_296);
        assert_eq!(cfg.rpc.max_http_connections, i64::MAX);
        // Beyond int64, fractional, and exponent numbers are rejected like Go `int`.
        for bad in [
            br#"{"Net":{"MaxPeers":9223372036854775808}}"#.as_slice(),
            br#"{"Net":{"MaxPeers":1.5}}"#.as_slice(),
            br#"{"Net":{"MaxPeers":1e3}}"#.as_slice(),
        ] {
            assert!(default_node_config().apply_json_overlay(bad).is_err());
        }
    }
}
