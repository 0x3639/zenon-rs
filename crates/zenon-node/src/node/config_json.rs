//! Go `encoding/json`-compatible decoding of [`Config`] and its nested sections.
//!
//! Mirrors `json.Unmarshal(data, &cfg)` semantics exactly:
//! - Object keys are processed in **document order**, so the last occurrence of a key wins
//!   (also across differently-cased spellings of the same field).
//! - Keys match struct fields **case-insensitively** (`bytes.EqualFold`: ASCII case folding plus
//!   Unicode simple folding, so `U+017F` `ſ` folds to `S` and `U+212A` `K` folds to `K`), with
//!   exact matches preferred; unknown keys are ignored.
//! - Nested struct sections (`RPC`, `Net`) are merged into the existing value, `Producer` (a Go
//!   pointer) is allocated on demand and set to `nil` by JSON `null`, slices are replaced
//!   wholesale (`null` clears them), and `null` leaves scalar fields untouched.
//! - Type mismatches do not abort decoding: like Go, every remaining field is still applied and
//!   the **first** error is returned.

use std::fmt;

use serde::de::{self, Deserializer, MapAccess, SeqAccess, Visitor};
use serde::Deserialize;

use crate::node::config::{Config, NetConfig, ProducerConfig, RPCConfig, Secret};

/// JSON value preserving object key order and duplicate keys exactly as written.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum OrderedJson {
    Null,
    Bool(bool),
    Number(serde_json::Number),
    String(String),
    Array(Vec<OrderedJson>),
    Object(Vec<(String, OrderedJson)>),
}

impl OrderedJson {
    fn kind(&self) -> &'static str {
        match self {
            OrderedJson::Null => "null",
            OrderedJson::Bool(_) => "bool",
            OrderedJson::Number(_) => "number",
            OrderedJson::String(_) => "string",
            OrderedJson::Array(_) => "array",
            OrderedJson::Object(_) => "object",
        }
    }
}

impl<'de> Deserialize<'de> for OrderedJson {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct OrderedVisitor;

        impl<'de> Visitor<'de> for OrderedVisitor {
            type Value = OrderedJson;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("any JSON value")
            }

            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(OrderedJson::Null)
            }

            fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(OrderedJson::Null)
            }

            fn visit_some<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
                OrderedJson::deserialize(d)
            }

            fn visit_bool<E: de::Error>(self, v: bool) -> Result<Self::Value, E> {
                Ok(OrderedJson::Bool(v))
            }

            fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> {
                Ok(OrderedJson::Number(v.into()))
            }

            fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> {
                Ok(OrderedJson::Number(v.into()))
            }

            fn visit_f64<E: de::Error>(self, v: f64) -> Result<Self::Value, E> {
                serde_json::Number::from_f64(v)
                    .map(OrderedJson::Number)
                    .ok_or_else(|| E::custom("non-finite JSON number"))
            }

            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                Ok(OrderedJson::String(v.to_owned()))
            }

            fn visit_string<E: de::Error>(self, v: String) -> Result<Self::Value, E> {
                Ok(OrderedJson::String(v))
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut out = Vec::new();
                while let Some(elem) = seq.next_element::<OrderedJson>()? {
                    out.push(elem);
                }
                Ok(OrderedJson::Array(out))
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut out = Vec::new();
                while let Some((k, v)) = map.next_entry::<String, OrderedJson>()? {
                    out.push((k, v));
                }
                Ok(OrderedJson::Object(out))
            }
        }

        deserializer.deserialize_any(OrderedVisitor)
    }
}

/// Error raised by Go-compatible config decoding (`json.UnmarshalTypeError` equivalent).
#[derive(Debug)]
struct TypeError(String);

impl fmt::Display for TypeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Records only the earliest decoding error (Go `decodeState.saveError`).
#[derive(Default)]
struct Errors(Option<TypeError>);

impl Errors {
    fn save(&mut self, msg: String) {
        if self.0.is_none() {
            self.0 = Some(TypeError(msg));
        }
    }

    fn mismatch(&mut self, field: &str, want: &str, got: &OrderedJson) {
        self.save(format!(
            "json: cannot unmarshal {} into Go struct field {field} of type {want}",
            got.kind()
        ));
    }

    fn finish<E: de::Error>(self) -> Result<(), E> {
        match self.0 {
            Some(err) => Err(E::custom(err)),
            None => Ok(()),
        }
    }
}

/// Folds one rune the way Go `encoding/json` `foldRune` does for every rune whose simple fold
/// orbit contains an ASCII letter (the only runes that can equal an ASCII field name).
fn fold_char(c: char) -> char {
    match c {
        'a'..='z' => c.to_ascii_uppercase(),
        '\u{017F}' => 'S', // LATIN SMALL LETTER LONG S folds with S / s
        '\u{212A}' => 'K', // KELVIN SIGN folds with K / k
        other => other,
    }
}

/// Reports whether JSON object key `key` selects the Go struct field named `field`
/// (exact match, or `bytes.EqualFold`).
pub(crate) fn key_matches(key: &str, field: &str) -> bool {
    if key == field {
        return true;
    }
    let mut k = key.chars().map(fold_char);
    let mut f = field.chars().map(fold_char);
    loop {
        match (k.next(), f.next()) {
            (None, None) => return true,
            (Some(a), Some(b)) if a == b => continue,
            _ => return false,
        }
    }
}

/// Resolves `key` to the canonical field name among `fields` (exact match preferred).
fn resolve<'f>(key: &str, fields: &[&'f str]) -> Option<&'f str> {
    if let Some(exact) = fields.iter().find(|f| **f == key) {
        return Some(exact);
    }
    fields.iter().copied().find(|f| key_matches(key, f))
}

fn set_string(errs: &mut Errors, path: &str, target: &mut String, v: &OrderedJson) {
    match v {
        OrderedJson::Null => {}
        OrderedJson::String(s) => *target = s.clone(),
        other => errs.mismatch(path, "string", other),
    }
}

fn set_secret(errs: &mut Errors, path: &str, target: &mut Secret, v: &OrderedJson) {
    match v {
        OrderedJson::Null => {}
        OrderedJson::String(s) => *target = Secret::from(s.as_str()),
        other => errs.mismatch(path, "node.Secret", other),
    }
}

fn set_bool(errs: &mut Errors, path: &str, target: &mut bool, v: &OrderedJson) {
    match v {
        OrderedJson::Null => {}
        OrderedJson::Bool(b) => *target = *b,
        other => errs.mismatch(path, "bool", other),
    }
}

fn set_int(errs: &mut Errors, path: &str, target: &mut i64, v: &OrderedJson) {
    match v {
        OrderedJson::Null => {}
        OrderedJson::Number(n) => match n.as_i64() {
            Some(n) => *target = n,
            None => errs.save(format!(
                "json: cannot unmarshal number {n} into Go struct field {path} of type int"
            )),
        },
        other => errs.mismatch(path, "int", other),
    }
}

fn set_u32(errs: &mut Errors, path: &str, target: &mut u32, v: &OrderedJson) {
    match v {
        OrderedJson::Null => {}
        OrderedJson::Number(n) => match n.as_u64().and_then(|n| u32::try_from(n).ok()) {
            Some(n) => *target = n,
            None => errs.save(format!(
                "json: cannot unmarshal number {n} into Go struct field {path} of type uint32"
            )),
        },
        other => errs.mismatch(path, "uint32", other),
    }
}

fn set_string_vec(errs: &mut Errors, path: &str, target: &mut Vec<String>, v: &OrderedJson) {
    match v {
        OrderedJson::Null => target.clear(),
        OrderedJson::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                let mut s = String::new();
                set_string(errs, path, &mut s, item);
                out.push(s);
            }
            *target = out;
        }
        other => errs.mismatch(path, "[]string", other),
    }
}

const PRODUCER_FIELDS: &[&str] = &["Address", "Index", "KeyFilePath", "Password"];

fn decode_producer(errs: &mut Errors, target: &mut Option<ProducerConfig>, v: &OrderedJson) {
    let entries = match v {
        OrderedJson::Null => {
            *target = None;
            return;
        }
        OrderedJson::Object(entries) => entries,
        other => {
            errs.mismatch("Config.Producer", "node.ProducerConfig", other);
            return;
        }
    };
    let prod = target.get_or_insert_with(ProducerConfig::default);
    for (k, val) in entries {
        match resolve(k, PRODUCER_FIELDS) {
            Some("Address") => set_string(errs, "Config.Producer.Address", &mut prod.address, val),
            Some("Index") => set_u32(errs, "Config.Producer.Index", &mut prod.index, val),
            Some("KeyFilePath") => set_string(
                errs,
                "Config.Producer.KeyFilePath",
                &mut prod.key_file_path,
                val,
            ),
            Some("Password") => {
                set_secret(errs, "Config.Producer.Password", &mut prod.password, val)
            }
            _ => {}
        }
    }
}

const RPC_FIELDS: &[&str] = &[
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
    "MaxHTTPConnections",
    "MaxWSConnections",
];

fn decode_rpc(errs: &mut Errors, t: &mut RPCConfig, v: &OrderedJson) {
    let entries = match v {
        OrderedJson::Null => return,
        OrderedJson::Object(entries) => entries,
        other => {
            errs.mismatch("Config.RPC", "node.RPCConfig", other);
            return;
        }
    };
    for (k, val) in entries {
        let Some(field) = resolve(k, RPC_FIELDS) else {
            continue;
        };
        let path = format!("Config.RPC.{field}");
        match field {
            "EnableHTTP" => set_bool(errs, &path, &mut t.enable_http, val),
            "EnableWS" => set_bool(errs, &path, &mut t.enable_ws, val),
            "HTTPHost" => set_string(errs, &path, &mut t.http_host, val),
            "HTTPPort" => set_int(errs, &path, &mut t.http_port, val),
            "WSHost" => set_string(errs, &path, &mut t.ws_host, val),
            "WSPort" => set_int(errs, &path, &mut t.ws_port, val),
            "Endpoints" => set_string_vec(errs, &path, &mut t.endpoints, val),
            "HTTPVirtualHosts" => set_string_vec(errs, &path, &mut t.http_virtual_hosts, val),
            "HTTPCors" => set_string_vec(errs, &path, &mut t.http_cors, val),
            "WSOrigins" => set_string_vec(errs, &path, &mut t.ws_origins, val),
            "MaxSubscriptionsPerConn" => {
                set_int(errs, &path, &mut t.max_subscriptions_per_conn, val)
            }
            "MaxSubscriptions" => set_int(errs, &path, &mut t.max_subscriptions, val),
            "MaxWSConnectionsPerIP" => set_int(errs, &path, &mut t.max_ws_connections_per_ip, val),
            "MaxConcurrentHTTPRequests" => {
                set_int(errs, &path, &mut t.max_concurrent_http_requests, val)
            }
            "MaxHTTPConnections" => set_int(errs, &path, &mut t.max_http_connections, val),
            "MaxWSConnections" => set_int(errs, &path, &mut t.max_ws_connections, val),
            _ => {}
        }
    }
}

const NET_FIELDS: &[&str] = &[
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

fn decode_net(errs: &mut Errors, t: &mut NetConfig, v: &OrderedJson) {
    let entries = match v {
        OrderedJson::Null => return,
        OrderedJson::Object(entries) => entries,
        other => {
            errs.mismatch("Config.Net", "node.NetConfig", other);
            return;
        }
    };
    for (k, val) in entries {
        let Some(field) = resolve(k, NET_FIELDS) else {
            continue;
        };
        let path = format!("Config.Net.{field}");
        match field {
            "ListenHost" => set_string(errs, &path, &mut t.listen_host, val),
            "ListenPort" => set_int(errs, &path, &mut t.listen_port, val),
            "P2PBackend" => set_string(errs, &path, &mut t.p2p_backend, val),
            "MinPeers" => set_int(errs, &path, &mut t.min_peers, val),
            "MinConnectedPeers" => set_int(errs, &path, &mut t.min_connected_peers, val),
            "MaxPeers" => set_int(errs, &path, &mut t.max_peers, val),
            "MaxPendingPeers" => set_int(errs, &path, &mut t.max_pending_peers, val),
            "Seeders" => set_string_vec(errs, &path, &mut t.seeders, val),
            "BootstrapPeers" => set_string_vec(errs, &path, &mut t.bootstrap_peers, val),
            "NATPortMap" => set_bool(errs, &path, &mut t.nat_port_map, val),
            "PeerstoreDir" => match val {
                // `*string` field: null resets the pointer to nil.
                OrderedJson::Null => t.peerstore_dir = None,
                OrderedJson::String(s) => t.peerstore_dir = Some(s.clone()),
                other => errs.mismatch(&path, "string", other),
            },
            _ => {}
        }
    }
}

const CONFIG_FIELDS: &[&str] = &[
    "DataPath",
    "WalletPath",
    "GenesisFile",
    "Name",
    "LogLevel",
    "PlasmaProfile",
    "Producer",
    "RPC",
    "Net",
];

fn decode_config(errs: &mut Errors, t: &mut Config, v: &OrderedJson) {
    let entries = match v {
        OrderedJson::Null => return,
        OrderedJson::Object(entries) => entries,
        other => {
            errs.save(format!(
                "json: cannot unmarshal {} into Go value of type node.Config",
                other.kind()
            ));
            return;
        }
    };
    for (k, val) in entries {
        match resolve(k, CONFIG_FIELDS) {
            Some("DataPath") => set_string(errs, "Config.DataPath", &mut t.data_path, val),
            Some("WalletPath") => set_string(errs, "Config.WalletPath", &mut t.wallet_path, val),
            Some("GenesisFile") => set_string(errs, "Config.GenesisFile", &mut t.genesis_file, val),
            Some("Name") => set_string(errs, "Config.Name", &mut t.name, val),
            Some("LogLevel") => set_string(errs, "Config.LogLevel", &mut t.log_level, val),
            Some("PlasmaProfile") => {
                set_string(errs, "Config.PlasmaProfile", &mut t.plasma_profile, val)
            }
            Some("Producer") => decode_producer(errs, &mut t.producer, val),
            Some("RPC") => decode_rpc(errs, &mut t.rpc, val),
            Some("Net") => decode_net(errs, &mut t.net, val),
            _ => {}
        }
    }
}

/// Applies Go `json.Unmarshal(data, cfg)` onto an existing [`Config`].
pub(crate) fn unmarshal_into_config(
    cfg: &mut Config,
    data: &[u8],
) -> Result<(), serde_json::Error> {
    let value: OrderedJson = serde_json::from_slice(data)?;
    let mut errs = Errors::default();
    decode_config(&mut errs, cfg, &value);
    errs.finish()
}

/// Generates a Go-compatible `Deserialize` impl decoding onto the zero value of the type.
macro_rules! go_json_deserialize {
    ($ty:ty, $zero:expr, $decode:expr) => {
        impl<'de> Deserialize<'de> for $ty {
            fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                let value = OrderedJson::deserialize(deserializer)?;
                let mut out: $ty = $zero;
                let mut errs = Errors::default();
                ($decode)(&mut errs, &mut out, &value);
                errs.finish()?;
                Ok(out)
            }
        }
    };
}

go_json_deserialize!(Config, Config::zero(), decode_config);
go_json_deserialize!(RPCConfig, RPCConfig::default(), decode_rpc);
go_json_deserialize!(NetConfig, NetConfig::default(), decode_net);
go_json_deserialize!(
    ProducerConfig,
    ProducerConfig::default(),
    |errs: &mut Errors, out: &mut ProducerConfig, v: &OrderedJson| {
        let mut slot = Some(std::mem::take(out));
        decode_producer(errs, &mut slot, v);
        *out = slot.unwrap_or_default();
    }
);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::node::defaults::default_node_config;

    #[test]
    fn test_key_matches_go_equal_fold() {
        assert!(key_matches("DataPath", "DataPath"));
        assert!(key_matches("datapath", "DataPath"));
        assert!(key_matches("DATAPATH", "DataPath"));
        assert!(key_matches("httpport", "HTTPPort"));
        // U+017F LATIN SMALL LETTER LONG S folds to S; U+212A KELVIN SIGN folds to K.
        assert!(key_matches("\u{017F}eeders", "Seeders"));
        assert!(key_matches("\u{212A}eyFilePath", "KeyFilePath"));
        assert!(key_matches("natportmap", "NATPortMap"));
        assert!(!key_matches("data_path", "DataPath"));
        assert!(!key_matches("DataPat", "DataPath"));
        assert!(!key_matches("DataPathX", "DataPath"));
        // Non-folding non-ASCII runes never match ASCII names.
        assert!(!key_matches("D\u{0430}taPath", "DataPath"));
    }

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
        assert_eq!(cfg.data_path, "/tmp/znn-lower");
        assert_eq!(cfg.wallet_path, "/tmp/znn-wallet");
        assert_eq!(cfg.genesis_file, "/nonexistent");
        assert_eq!(cfg.name, "lower");
        assert_eq!(cfg.log_level, "debug");
        assert_eq!(cfg.plasma_profile, "Flat");
        let p = cfg.producer.as_ref().unwrap();
        assert_eq!(p.address, "z1qq");
        assert_eq!(p.index, 2);
        assert_eq!(p.key_file_path, "/k");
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
        assert_eq!(cfg.data_path, "/tmp/x");
        assert_eq!(cfg.genesis_file, "/nonexistent");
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
        assert_eq!(cfg.producer.unwrap().key_file_path, "/kf");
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

    #[test]
    fn test_go_int_fields_accept_full_64_bit_range() {
        let mut cfg = default_node_config();
        cfg.apply_json_overlay(
            br#"{"Net":{"MaxPeers":3000000000,"MaxPendingPeers":-4294967296},"RPC":{"MaxHTTPConnections":9223372036854775807}}"#,
        )
        .unwrap();
        assert_eq!(cfg.net.max_peers, 3_000_000_000);
        assert_eq!(cfg.net.max_pending_peers, -4_294_967_296);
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

    #[test]
    fn test_deserialize_impls_are_case_insensitive() {
        let rpc: RPCConfig = serde_json::from_str(r#"{"httpport":7,"enablehttp":true}"#).unwrap();
        assert_eq!(rpc.http_port, 7);
        assert!(rpc.enable_http);
        let net: NetConfig = serde_json::from_str(r#"{"maxpeers":3,"peerstoredir":null}"#).unwrap();
        assert_eq!(net.max_peers, 3);
        assert_eq!(net.peerstore_dir, None);
        let cfg: Config = serde_json::from_str(r#"{"name":"n","producer":{"index":1}}"#).unwrap();
        assert_eq!(cfg.name, "n");
        assert_eq!(cfg.producer.unwrap().index, 1);
        assert!(serde_json::from_str::<Config>("[1]").is_err());
    }
}
