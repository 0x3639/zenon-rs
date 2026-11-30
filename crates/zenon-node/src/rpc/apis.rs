//! RPC API module registration (`rpc/apis.go`).
//!
//! Pairs wire namespaces (`ledger`, `stats`, and all 12 `embedded.*` contracts plus
//! per-instance `ledgerSubscribe`) with their `RpcService` implementations.

use std::sync::Arc;

use zenon_p2p::Server as P2pServer;

use crate::rpc::api::embedded::{
    AcceleratorApi, BridgeApi, HtlcApi, LiquidityApi, PillarApi, PlasmaApi, PtlcApi, SentinelApi,
    SporkApi, StakeApi, SwapApi, TokenApi,
};
use crate::rpc::api::ledger::LedgerApi;
use crate::rpc::api::stats::StatsApi;
use crate::rpc::api::subscribe::SubscribeServer;
use crate::rpc::server::Api;
use crate::zenon::Zenon;

fn get_api(z: &Arc<dyn Zenon>, p2p: Option<Arc<dyn P2pServer>>, api_module: &str) -> Vec<Api> {
    match api_module {
        "ledger" => vec![Api {
            namespace: "ledger".to_owned(),
            version: "1.0".to_owned(),
            service: Arc::new(LedgerApi::new(Arc::clone(z))),
            public: true,
        }],
        "ledgerSubscribe" => {
            let sub_server = z
                .subscribe_server()
                .and_then(|hook| hook.as_any_arc().downcast::<SubscribeServer>().ok())
                .expect(
                    "Zenon must attach a started per-instance SubscribeServer before calling get_apis(\"ledgerSubscribe\")",
                );
            assert!(
                sub_server.is_started(),
                "must start SubscribeServer before calling get_apis(\"ledgerSubscribe\")"
            );
            vec![Api {
                namespace: "ledger".to_owned(),
                version: "1.0".to_owned(),
                service: sub_server.api(),
                public: true,
            }]
        }
        "embedded" => vec![
            Api {
                namespace: "embedded.token".to_owned(),
                version: "1.0".to_owned(),
                service: Arc::new(TokenApi::new(z)),
                public: true,
            },
            Api {
                namespace: "embedded.sentinel".to_owned(),
                version: "1.0".to_owned(),
                service: Arc::new(SentinelApi::new(z)),
                public: true,
            },
            Api {
                namespace: "embedded.pillar".to_owned(),
                version: "1.0".to_owned(),
                service: Arc::new(PillarApi::new(z, false)),
                public: true,
            },
            Api {
                namespace: "embedded.plasma".to_owned(),
                version: "1.0".to_owned(),
                service: Arc::new(PlasmaApi::new(z)),
                public: true,
            },
            Api {
                namespace: "embedded.stake".to_owned(),
                version: "1.0".to_owned(),
                service: Arc::new(StakeApi::new(z)),
                public: true,
            },
            Api {
                namespace: "embedded.swap".to_owned(),
                version: "1.0".to_owned(),
                service: Arc::new(SwapApi::new(z)),
                public: true,
            },
            Api {
                namespace: "embedded.spork".to_owned(),
                version: "1.0".to_owned(),
                service: Arc::new(SporkApi::new(z)),
                public: true,
            },
            Api {
                namespace: "embedded.accelerator".to_owned(),
                version: "1.0".to_owned(),
                service: Arc::new(AcceleratorApi::new(z)),
                public: true,
            },
            Api {
                namespace: "embedded.htlc".to_owned(),
                version: "1.0".to_owned(),
                service: Arc::new(HtlcApi::new(z)),
                public: true,
            },
            Api {
                namespace: "embedded.ptlc".to_owned(),
                version: "1.0".to_owned(),
                service: Arc::new(PtlcApi::new(z)),
                public: true,
            },
            Api {
                namespace: "embedded.bridge".to_owned(),
                version: "1.0".to_owned(),
                service: Arc::new(BridgeApi::new(z)),
                public: true,
            },
            Api {
                namespace: "embedded.liquidity".to_owned(),
                version: "1.0".to_owned(),
                service: Arc::new(LiquidityApi::new(z)),
                public: true,
            },
        ],
        "stats" => vec![Api {
            namespace: "stats".to_owned(),
            version: "1.0".to_owned(),
            service: Arc::new(StatsApi::new(Arc::clone(z), p2p)),
            public: true,
        }],
        _ => Vec::new(),
    }
}

/// Returns the `rpc::server::Api` entries for the requested modules in order.
pub fn get_apis(
    z: &Arc<dyn Zenon>,
    p2p: Option<Arc<dyn P2pServer>>,
    api_modules: &[&str],
) -> Vec<Api> {
    let mut apis = Vec::new();
    for module in api_modules {
        apis.extend(get_api(z, p2p.clone(), module));
    }
    apis
}

/// Returns the full set of public RPC API entries (`ledger`, `ledgerSubscribe`, `embedded`, `stats`).
pub fn get_public_apis(z: &Arc<dyn Zenon>, p2p: Option<Arc<dyn P2pServer>>) -> Vec<Api> {
    get_apis(z, p2p, &["ledger", "ledgerSubscribe", "embedded", "stats"])
}
