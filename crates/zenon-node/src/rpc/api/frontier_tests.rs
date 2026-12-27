//! Everything an answer says is from one frontier, also when momentums come while it is put
//! together: each method of go-zenon-v1 `internal/rpc` reads one pinned `MomentumStore`, and lays
//! the pending blocks over it (`AccountPool.FrontierAccountStoreOverMomentumStoreErr`).
//!
//! Each test runs with momentums that are on disk already, as nearly all are on a node, and with
//! ones that are only staged ([`staged_and_durable`]): after a rollback a store that was pinned
//! before still reads the staged ones, but not the others.

use std::ops::Deref;
use std::sync::Arc;

use serde_json::{json, Value};
use tokio::runtime::Runtime;
use zenon_abi::abi::AbiValue;
use zenon_abi::constants::TOKEN_ISSUE_AMOUNT;
use zenon_abi::definition::{
    ABI_PILLARS, ABI_PLASMA, ABI_TOKEN, BURN_METHOD_NAME, FUSE_METHOD_NAME, ISSUE_METHOD_NAME,
    UPDATE_PILLAR_METHOD_NAME,
};
use zenon_chain::test_hooks::{ChainTestHooks, Moment};
use zenon_common::cancel::CancellationToken;
use zenon_common::math::{WireInt, I512};
use zenon_common::types::{
    Address, HashHeight, ZenonTokenStandard, PILLAR_CONTRACT, PLASMA_CONTRACT, QSR_TOKEN_STANDARD,
    TOKEN_CONTRACT, ZNN_TOKEN_STANDARD,
};
use zenon_genesis::mock as g;
use zenon_nom::{AccountBlock, Momentum, BLOCK_TYPE_USER_SEND};

use crate::rpc::api::embedded::pillar::PillarApi;
use crate::rpc::api::embedded::plasma::{GetRequiredParam, PlasmaApi};
use crate::rpc::api::ledger::LedgerApi;
use crate::rpc::api::utils::{ChainFrontier, Frontier, FrontierContext, FrontierSource};
use crate::rpc::get_public_apis;
use crate::rpc::server::{RpcCallError, RpcContext, Server};
use crate::zenon::mock::{new_mock_zenon, MockZenon, MockZenonImpl, SKIP_VM_CHANGES};
use crate::zenon::Zenon;

/// What the tests change the chain with.
#[derive(Clone)]
struct Writer {
    z: Arc<MockZenonImpl>,
    /// Momentums go to disk at once.
    durable: bool,
}

impl Writer {
    fn insert_momentum(&self) {
        self.z.insert_new_momentum();
        self.settle();
    }

    fn settle(&self) {
        if self.durable {
            self.z.chain().drain_storage().unwrap();
        }
    }

    fn roll_back_to(&self, target: HashHeight) {
        let chain = self.z.chain();
        let insert = chain.acquire_insert("rollback");
        chain.rollback_to(&insert, target).unwrap();
    }

    fn insert(&self, block: AccountBlock) -> AccountBlock {
        self.z
            .insert_send_block(block, None, SKIP_VM_CHANGES)
            .unwrap()
    }

    fn send(&self, from: Address, to: Address, amount: i64) -> AccountBlock {
        self.insert(AccountBlock {
            address: from,
            to_address: to,
            token_standard: ZNN_TOKEN_STANDARD,
            amount: WireInt::from(amount),
            ..AccountBlock::default()
        })
    }

    /// Changes what every reader below says: USER1's blocks, balance and fused QSR, the supply of
    /// ZNN, and a pillar.
    fn change_everything(&self, percentage: u8) {
        self.send(g::USER1.address, g::USER2.address, 1);
        self.insert(AccountBlock {
            address: g::USER1.address,
            to_address: TOKEN_CONTRACT,
            token_standard: ZNN_TOKEN_STANDARD,
            amount: WireInt::from(1_i64),
            data: ABI_TOKEN.pack_method(BURN_METHOD_NAME, &[]).unwrap(),
            ..AccountBlock::default()
        });
        self.fuse_for(g::USER1.address);
        let args = [
            AbiValue::String(g::PILLAR1_NAME.into()),
            AbiValue::Address(g::PILLAR1.address),
            AbiValue::Address(g::PILLAR1.address),
            AbiValue::Uint8(percentage),
            AbiValue::Uint8(100),
        ];
        self.insert(AccountBlock {
            address: g::PILLAR1.address,
            to_address: PILLAR_CONTRACT,
            data: ABI_PILLARS
                .pack_method(UPDATE_PILLAR_METHOD_NAME, &args)
                .unwrap(),
            ..AccountBlock::default()
        });
        // The second one has the receives of the contracts.
        self.insert_momentum();
        self.insert_momentum();
    }

    fn fuse_for(&self, beneficiary: Address) {
        self.insert(AccountBlock {
            address: g::USER2.address,
            to_address: PLASMA_CONTRACT,
            token_standard: QSR_TOKEN_STANDARD,
            amount: WireInt::from(10 * g::ZEXP),
            data: ABI_PLASMA
                .pack_method(FUSE_METHOD_NAME, &[AbiValue::Address(beneficiary)])
                .unwrap(),
            ..AccountBlock::default()
        });
    }

    fn issue_token(&self) -> ZenonTokenStandard {
        let args = [
            AbiValue::String("Later".into()),
            AbiValue::String("LTR".into()),
            AbiValue::String("later.test".into()),
            AbiValue::BigInt(I512::from(100_i64)),
            AbiValue::BigInt(I512::from(1000_i64)),
            AbiValue::Uint8(1),
            AbiValue::Bool(true),
            AbiValue::Bool(true),
            AbiValue::Bool(false),
        ];
        let issue = self.insert(AccountBlock {
            address: g::USER1.address,
            to_address: TOKEN_CONTRACT,
            token_standard: ZNN_TOKEN_STANDARD,
            amount: WireInt::from_u256(TOKEN_ISSUE_AMOUNT),
            data: ABI_TOKEN.pack_method(ISSUE_METHOD_NAME, &args).unwrap(),
            ..AccountBlock::default()
        });
        self.insert_momentum();
        self.insert_momentum();
        ZenonTokenStandard::new(&[issue.hash.bytes()])
    }
}

struct Node {
    writer: Writer,
    hooks: Arc<ChainTestHooks>,
    server: Arc<Server>,
    runtime: Runtime,
}

impl Deref for Node {
    type Target = Writer;
    fn deref(&self) -> &Writer {
        &self.writer
    }
}

fn staged_and_durable(test: impl Fn(&Node)) {
    for durable in [false, true] {
        println!("durable: {durable}");
        test(&Node::new(durable));
    }
}

impl Node {
    fn new(durable: bool) -> Self {
        let z = new_mock_zenon();
        let hooks = ChainTestHooks::new();
        z.chain().set_test_hooks(Arc::clone(&hooks));
        let server = Server::new();
        for api in get_public_apis(&(Arc::clone(&z) as Arc<dyn Zenon>), None) {
            let service = api.service.as_ref();
            server.register_name(&api.namespace, service).unwrap();
        }
        let writer = Writer { z, durable };
        writer.settle();
        Self {
            writer,
            hooks,
            server,
            runtime: Runtime::new().unwrap(),
        }
    }

    fn reply(&self, method: &str, params: &Value) -> Value {
        let request = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
        let request = serde_json::to_vec(&request).unwrap();
        let ctx = RpcContext::new(CancellationToken::new());
        let reply = self
            .runtime
            .block_on(self.server.serve_single_request_bytes(ctx, &request));
        serde_json::from_slice(&reply.unwrap()).unwrap()
    }

    fn ask(&self, method: &str, params: &Value) -> Value {
        let mut reply = self.reply(method, params);
        assert_eq!(reply.get("error"), None, "{method}");
        reply["result"].take()
    }

    /// What `read` returns when `change` happens right before or after it pins the frontier.
    fn during<T>(
        &self,
        moment: Moment,
        change: impl FnOnce(&Writer) + Send + 'static,
        read: impl FnOnce() -> T,
    ) -> T {
        let writer = self.writer.clone();
        let (done, is_done) = std::sync::mpsc::channel();
        self.hooks.interrupt_frontier_store(moment, move || {
            change(&writer);
            done.send(()).unwrap();
        });
        let answer = read();
        is_done.try_recv().expect("the frontier was not pinned");
        answer
    }

    fn ask_during(
        &self,
        moment: Moment,
        change: impl FnOnce(&Writer) + Send + 'static,
        method: &str,
        params: &Value,
    ) -> Value {
        self.during(moment, change, || self.ask(method, params))
    }

    fn frontier(&self) -> HashHeight {
        let store = self.z.chain().get_frontier_momentum_store().unwrap();
        store.identifier().unwrap()
    }
}

impl Drop for Node {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            self.z.stop_panic();
        }
    }
}

/// The momentums come right before or after the frontier is pinned.
#[test]
fn an_answer_is_from_before_or_after_the_momentums_in_between() {
    staged_and_durable(|node| {
        let user = g::USER1.address;
        let block = node.send(user, g::USER2.address, 1);
        node.change_everything(1);
        let readers = [
            ("ledger.getAccountBlockByHash", json!([block.hash])),
            ("ledger.getAccountBlocksByHeight", json!([user, 1, 100])),
            ("ledger.getAccountBlocksByPage", json!([user, 0, 100])),
            ("ledger.getAccountInfoByAddress", json!([user])),
            (
                "ledger.getUnreceivedBlocksByAddress",
                json!([g::USER2.address, 0, 50]),
            ),
            ("embedded.pillar.getAll", json!([0, 10])),
            ("embedded.pillar.getByName", json!([g::PILLAR1_NAME])),
            ("embedded.pillar.getDelegatedPillar", json!([user])),
            (
                "embedded.plasma.getEntriesByAddress",
                json!([g::USER2.address, 0, 100]),
            ),
            ("embedded.token.getByZts", json!([ZNN_TOKEN_STANDARD])),
        ];
        let mut percentage = 1;
        let mut mixed = Vec::new();
        for (method, params) in &readers {
            for moment in [Moment::Before, Moment::After] {
                percentage += 1;
                let change = move |writer: &Writer| writer.change_everything(percentage);
                let before = node.ask(method, params);
                let during = node.ask_during(moment, change, method, params);
                let after = node.ask(method, params);
                assert_ne!(before, after, "{method}");
                let expected = match moment {
                    Moment::Before => after,
                    Moment::After => before,
                };
                if during != expected {
                    mixed.push((method, moment));
                }
            }
        }
        assert_eq!(mixed, []);
    });
}

/// A block that stays, and two that a rollback to the frontier of now takes back. USER6 has QSR
/// fused, but less than an account can use, as the others have.
fn before_a_rollback(node: &Node) -> (HashHeight, AccountBlock) {
    node.fuse_for(g::USER6.address);
    node.send(g::USER1.address, g::USER2.address, 1);
    node.insert_momentum();
    node.insert_momentum();
    let target = node.frontier();
    (target, send_both(node))
}

fn send_both(node: &Node) -> AccountBlock {
    let block = node.send(g::USER1.address, g::USER2.address, 1);
    node.send(g::USER6.address, g::USER2.address, 0);
    node.insert_momentum();
    block
}

/// The same when the last momentum is taken back.
#[test]
fn an_answer_is_from_before_or_after_a_rollback_in_between() {
    staged_and_durable(|node| {
        let (user, poor) = (g::USER1.address, g::USER6.address);
        let (target, block) = before_a_rollback(node);
        let readers = [
            ("ledger.getAccountBlockByHash", json!([block.hash])),
            ("ledger.getAccountBlocksByHeight", json!([user, 1, 100])),
            ("ledger.getAccountBlocksByPage", json!([user, 0, 100])),
            ("ledger.getAccountInfoByAddress", json!([user])),
            ("ledger.getFrontierAccountBlock", json!([user])),
            (
                "ledger.getUnreceivedBlocksByAddress",
                json!([g::USER2.address, 0, 50]),
            ),
            ("embedded.pillar.getDelegatedPillar", json!([user])),
            ("embedded.plasma.get", json!([poor])),
            (
                "embedded.plasma.getRequiredPoWForAccountBlock",
                json!([{ "address": poor, "blockType": 2, "toAddress": user }]),
            ),
            ("embedded.token.getByZts", json!([ZNN_TOKEN_STANDARD])),
        ];
        let mut mixed = Vec::new();
        for (method, params) in &readers {
            let before = node.ask(method, params);
            let change = move |writer: &Writer| writer.roll_back_to(target);
            let during = node.during(Moment::After, change, || node.reply(method, params));
            let after = node.ask(method, params);
            // The plasma that a block used is given back with its confirmation, and with its
            // removal. No block changed the token.
            let same = method.contains("plasma") || method.contains("token");
            assert_eq!(before == after, same, "{method}");
            if during["result"] != before && during["result"] != after {
                mixed.push((method, during));
            }
            send_both(node);
        }
        assert!(mixed.is_empty(), "{mixed:#?}");
    });
}

/// [`ChainFrontier`] with something that happens once the frontier is known.
struct Interrupted {
    source: Arc<ChainFrontier>,
    change: Box<dyn Fn() + Send + Sync>,
}

impl FrontierSource for Interrupted {
    fn frontier(&self) -> Result<Frontier, RpcCallError> {
        let frontier = self.source.frontier();
        (self.change)();
        frontier
    }

    fn committed_context(
        &self,
        address: Address,
    ) -> Result<Option<(Momentum, FrontierContext)>, RpcCallError> {
        let context = self.source.committed_context(address);
        (self.change)();
        context
    }
}

/// Once the frontier is known, a rollback changes nothing of what a contract reader says.
#[test]
fn a_contract_is_read_from_a_frontier_that_was_rolled_back() {
    staged_and_durable(|node| {
        let z = Arc::clone(&node.z) as Arc<dyn Zenon>;
        let (user, poor) = (g::USER1.address, g::USER6.address);
        let (target, _) = before_a_rollback(node);
        let writer = node.writer.clone();
        let source = ChainFrontier::new(z.chain(), z.params());
        let interrupted = Arc::new(Interrupted {
            source: Arc::clone(&source),
            change: Box::new(move || writer.roll_back_to(target)),
        });
        let quoted = GetRequiredParam {
            self_addr: poor,
            block_type: BLOCK_TYPE_USER_SEND,
            to_addr: Some(user),
            data: Vec::new(),
        };
        let plasma = |source| PlasmaApi::from_source(z.params(), source);

        type Reader<'a> = &'a dyn Fn(Arc<dyn FrontierSource>) -> String;
        let readers: [Reader<'_>; 3] = [
            &|source| {
                let pillar = PillarApi::from_source(&z, source).get_delegated_pillar(user);
                format!("{:?}", pillar.unwrap().unwrap())
            },
            &|source| format!("{:?}", plasma(source).get(poor).unwrap()),
            &|source| {
                let quote = plasma(source).get_required_pow_for_account_block(quoted.clone());
                format!("{:?}", quote.unwrap())
            },
        ];
        for read in readers {
            let before = read(source.clone());
            assert_eq!(read(interrupted.clone()), before);
            assert_eq!(node.frontier(), target);
            send_both(node);
        }
    });
}

/// A request that has ended is not read again after a rollback. The second time there would be
/// nothing left to stop at.
#[test]
fn an_ended_request_is_not_answered_after_a_rollback() {
    staged_and_durable(|node| {
        let (target, block) = before_a_rollback(node);
        let ended = CancellationToken::new();
        let call = RpcContext::new(ended.clone());
        let api = LedgerApi::new(Arc::clone(&node.z) as Arc<dyn Zenon>).with_context(call.clone());
        let change = move |writer: &Writer| {
            writer.roll_back_to(target);
            ended.cancel();
        };
        let answer = node.during(Moment::After, change, || {
            api.get_account_blocks_by_height(block.address, block.height, 1)
        });
        assert_eq!(answer.unwrap_err().message(), call.end().message());
    });
}

/// A published block is judged on the tokens of the frontier that gave the chain id
/// (`publishRawTransactionAttempt`).
#[test]
fn a_published_block_is_judged_on_one_frontier() {
    staged_and_durable(|node| {
        // The same steps on another chain tell which token there will be.
        let token = Node::new(node.durable).issue_token();
        let block = AccountBlock {
            block_type: BLOCK_TYPE_USER_SEND,
            address: g::USER1.address,
            to_address: g::USER2.address,
            token_standard: token,
            ..AccountBlock::default()
        };
        let publish = || node.reply("ledger.publishRawTransaction", &json!([block]));
        let issue = move |writer: &Writer| assert_eq!(writer.issue_token(), token);
        let during = node.during(Moment::After, issue, publish);
        assert_eq!(during["error"]["message"], "data non existent");
        let after = publish();
        let refusal = after["error"]["message"].as_str().unwrap();
        assert_ne!(refusal, "data non existent");
    });
}

/// A block that a momentum takes from the pool is not listed as an unconfirmed one with its
/// confirmations. Neither is one that is back in the pool after a rollback.
#[test]
fn an_unconfirmed_block_has_no_confirmations() {
    staged_and_durable(|node| {
        let (method, params) = (
            "ledger.getUnconfirmedBlocksByAddress",
            json!([g::USER1.address, 0, 10]),
        );
        let target = node.frontier();
        for moment in [Moment::Before, Moment::After] {
            node.send(g::USER1.address, g::USER2.address, 1);
            assert_eq!(node.ask(method, &params)["count"], 1);
            let during = node.ask_during(moment, Writer::insert_momentum, method, &params);
            assert_eq!(during["count"], 0, "{moment:?}: {during}");
        }

        let change = move |writer: &Writer| {
            writer.roll_back_to(target);
            writer.send(g::USER1.address, g::USER2.address, 1);
        };
        let first = json!([g::USER1.address, 1, 100]);
        let confirmed = node.ask("ledger.getAccountBlocksByHeight", &first);
        let during = node.ask_during(Moment::After, change, method, &params);
        let hash = &during["list"][0]["hash"];
        let of_confirmed = |block: &Value| block["hash"] == *hash;
        assert!(confirmed["list"]
            .as_array()
            .unwrap()
            .iter()
            .any(of_confirmed));
        assert_eq!(during["list"][0]["confirmationDetail"], Value::Null);
        assert_eq!(during, node.ask(method, &params));
    });
}

/// The newest block of an account, and the plasma that its blocks used, are those of the pool at
/// the moment, as in go-zenon-v1 (`getFrontierAccountBlock`, `queryUsedChainPlasmaDelta`). What is
/// said about them is from the frontier: a block that came later has no confirmations, and has used
/// plasma.
#[test]
fn the_newest_block_and_the_used_plasma_are_from_the_pool() {
    staged_and_durable(|node| {
        let user = g::USER1.address;
        let sent = |writer: &Writer| {
            writer.send(g::USER1.address, g::USER2.address, 1);
            writer.insert_momentum();
        };
        let (newest, plasma) = ("ledger.getFrontierAccountBlock", "embedded.plasma.get");

        let during = node.ask_during(Moment::After, sent, newest, &json!([user]));
        let mut after = node.ask(newest, &json!([user]));
        assert_eq!(after["confirmationDetail"]["numConfirmations"], 1);
        after["confirmationDetail"] = Value::Null;
        assert_eq!(during, after);

        let required = "embedded.plasma.getRequiredPoWForAccountBlock";
        let param = json!([{ "address": user, "blockType": 2, "toAddress": user }]);
        let all = node.ask(plasma, &json!([user]));
        assert_eq!(all["currentPlasma"], all["maxPlasma"]);
        let left = all["maxPlasma"].as_u64().unwrap() - after["usedPlasma"].as_u64().unwrap();
        let during = node.ask_during(Moment::After, sent, plasma, &json!([user]));
        assert_eq!(during["currentPlasma"], left);
        assert_eq!(during["maxPlasma"], all["maxPlasma"]);
        let during = node.ask_during(Moment::After, sent, required, &param);
        assert_eq!(during["availablePlasma"], left);
        assert_eq!(node.ask(plasma, &json!([user])), all);
    });
}

/// The fused QSR, too, is that of the frontier.
#[test]
fn fused_qsr_is_from_the_frontier() {
    staged_and_durable(|node| {
        let user = g::USER6.address;
        let (method, params) = ("embedded.plasma.get", json!([user]));
        let before = node.ask(method, &params);
        let fuse = move |writer: &Writer| {
            writer.fuse_for(user);
            writer.insert_momentum();
            writer.insert_momentum();
        };
        let during = node.ask_during(Moment::After, fuse, method, &params);
        let after = node.ask(method, &params);
        for field in ["qsrAmount", "maxPlasma"] {
            assert_ne!(before[field], after[field]);
            assert_eq!(during[field], before[field], "{field}");
        }
    });
}
