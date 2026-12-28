//! Everything an answer says is from one frontier, also when momentums come while it is put
//! together: each method of go-zenon-v1 `internal/rpc` reads one pinned `MomentumStore`, and lays
//! the pending blocks over it (`AccountPool.FrontierAccountStoreOverMomentumStoreErr`).
//!
//! Each test runs with momentums that are on disk already, as nearly all are on a node, and with
//! ones that are only staged ([`staged_and_durable`]): a store that was pinned before a rollback
//! has the two from different places.

use std::collections::HashMap;
use std::ops::Deref;
use std::sync::Arc;

use serde_json::{json, Value};
use tokio::runtime::Runtime;
use zenon_abi::abi::AbiValue;
use zenon_abi::constants::TOKEN_ISSUE_AMOUNT;
use zenon_abi::definition::{
    ABI_PILLARS, ABI_PLASMA, ABI_TOKEN, BURN_METHOD_NAME, DELEGATE_METHOD_NAME, FUSE_METHOD_NAME,
    ISSUE_METHOD_NAME, UNDELEGATE_METHOD_NAME, UPDATE_PILLAR_METHOD_NAME,
};
use zenon_chain::test_hooks::{ChainTestHooks, Moment};
use zenon_common::cancel::CancellationToken;
use zenon_common::math::{WireInt, I512};
use zenon_common::types::{
    Address, HashHeight, PillarDelegationDetail, ZenonTokenStandard, PILLAR_CONTRACT,
    PLASMA_CONTRACT, QSR_TOKEN_STANDARD, TOKEN_CONTRACT, ZNN_TOKEN_STANDARD,
};
use zenon_consensus::chain_ticker::{ConsensusChain, ConsensusMomentumStore};
use zenon_consensus::storage::new_in_memory_consensus_db;
use zenon_consensus::{Consensus, ConsensusError, ConsensusImpl, ElectionManager, ElectionReader};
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
        let writer = Writer { z, durable };
        writer.settle();
        Self {
            writer,
            hooks,
            runtime: Runtime::new().unwrap(),
        }
    }

    /// From a server of its own, which cannot know the answer from an earlier question.
    fn reply(&self, method: &str, params: &Value) -> Value {
        let server = Server::new();
        for api in get_public_apis(&(Arc::clone(&self.z) as Arc<dyn Zenon>), None) {
            let service = api.service.as_ref();
            server.register_name(&api.namespace, service).unwrap();
        }
        let request = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
        let request = serde_json::to_vec(&request).unwrap();
        let ctx = RpcContext::new(CancellationToken::new());
        let reply = self
            .runtime
            .block_on(server.serve_single_request_bytes(ctx, &request));
        // The server is still there, but it reads nothing any more.
        let view = self.z.chain().momentum_pool().frontier_view();
        assert_eq!(view.height_log().removed_bytes(), 0, "{method}");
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

/// The same when the last momentum is taken back: a method that has pinned the frontier before that
/// answers as if nothing had happened.
#[test]
fn an_answer_is_from_before_or_after_a_rollback_in_between() {
    staged_and_durable(|node| {
        let (user, poor) = (g::USER1.address, g::USER6.address);
        let (target, block) = before_a_rollback(node);
        let last = target.height + 1;
        let readers = [
            ("ledger.getAccountBlockByHash", json!([block.hash])),
            ("ledger.getAccountBlocksByHeight", json!([user, 1, 100])),
            ("ledger.getAccountBlocksByPage", json!([user, 0, 100])),
            ("ledger.getAccountInfoByAddress", json!([user])),
            (
                "ledger.getUnreceivedBlocksByAddress",
                json!([g::USER2.address, 0, 50]),
            ),
            ("ledger.getFrontierMomentum", json!([])),
            ("ledger.getMomentumBeforeTime", json!([2_000_000_000])),
            ("ledger.getMomentumByHash", json!([node.frontier().hash])),
            ("ledger.getMomentumsByHeight", json!([1, 100])),
            ("ledger.getMomentumsByPage", json!([0, 100])),
            ("ledger.getDetailedMomentumsByHeight", json!([last, 1])),
            ("embedded.pillar.getAll", json!([0, 10])),
            ("embedded.pillar.getByName", json!([g::PILLAR1_NAME])),
            ("embedded.pillar.getByOwner", json!([g::PILLAR1.address])),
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
            for moment in [Moment::Before, Moment::After] {
                let before = node.ask(method, params);
                let change = move |writer: &Writer| writer.roll_back_to(target);
                let during = node.during(moment, change, || node.reply(method, params));
                let after = node.ask(method, params);
                // The plasma that a block used is given back with its confirmation, and with its
                // removal. No block changed the token.
                let same = method.contains("plasma") || method.contains("token");
                assert_eq!(before == after, same, "{method}");
                let expected = match moment {
                    Moment::Before => after,
                    Moment::After => before,
                };
                if during.get("error").is_some() || during["result"] != expected {
                    mixed.push((method, moment, during));
                }
                send_both(node);
            }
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
        let readers: [Reader<'_>; 4] = [
            &|source| {
                let pillars = PillarApi::from_source(&z, source).get_all(0, 10).unwrap();
                assert!(pillars
                    .list
                    .iter()
                    .any(|pillar| pillar.weight != WireInt::ZERO));
                format!("{pillars:?}")
            },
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

/// A consensus that does not know an election yet works it out on the chain it is asked about,
/// although a rollback has taken the momentum that decides it away
/// (`PointStore.delegationsAtWithStepper`, `LegacyDposV1.PillarDelegationsByEpoch`).
#[test]
fn an_election_is_worked_out_on_a_chain_that_was_rolled_back() {
    staged_and_durable(|node| {
        let chain = node.z.chain();
        node.send(g::USER1.address, g::USER2.address, 1);
        node.z.insert_momentums_to(25);
        let target = node.frontier();
        // The 30th momentum decides tick 2, which has begun with the 61st, and the 60th tick 3.
        for height in [28, 45, 62] {
            node.send(g::USER1.address, g::USER2.address, 1000);
            node.z.insert_momentums_to(height);
        }
        node.settle();
        let pinned = ConsensusChain::get_frontier_momentum_store(&*chain);
        let answers = || {
            let new = || ElectionManager::new(chain.clone(), new_in_memory_consensus_db(8, 8));
            let of_tick = |tick| new().delegations_by_tick_at(pinned.as_deref(), tick);
            let elected = |tick| new().election_by_tick_at(pinned.as_deref(), tick);
            let weights = [0, 2, 3].map(|tick| of_tick(tick).unwrap());
            let producers = [2, 3].map(|tick| elected(tick).unwrap().producers);
            let of_epoch = new().epoch_delegations_at(pinned.as_deref(), 0, 4);
            // What a ranking of the pillars is made of.
            let reader = || {
                let (db, params) = (new_in_memory_consensus_db(8, 8), chain.params());
                ConsensusImpl::with_db_and_params(db, chain.clone(), Arc::clone(params), true)
                    .fixed_pillar_reader_for_store(pinned.clone())
            };
            let ranked_by = reader().get_pillar_weights().unwrap();
            let stats = reader().epoch_stats(0).unwrap().unwrap();
            assert!(stats.total_blocks > 0 && stats.total_weight > I512::ZERO);
            (
                weights,
                of_epoch.unwrap().unwrap(),
                format!("{producers:?}"),
                (ranked_by, stats),
            )
        };
        let before = answers();
        let [first, second, third] = &before.0;
        assert!(first != second && second != third);

        node.roll_back_to(target);
        assert_eq!(answers(), before);
        // Another branch in its place is of no matter, either.
        node.send(g::USER1.address, g::USER2.address, 5000);
        node.z.insert_momentums_to(64);
        node.settle();
        assert_eq!(answers(), before);
    });
}

/// A node that has just started has none of the delegations of an epoch in memory. One walk down
/// the chain finds the same as a look at each tick on its own
/// (`LegacyDposV1.GetPillarDelegationsByEpoch`), for the VM, which has a momentum and no view, as
/// for a request.
#[test]
fn the_delegations_of_an_epoch_are_those_of_its_ticks() {
    const TICKS: u64 = 8;
    staged_and_durable(|node| {
        let chain = node.z.chain();
        let to_pillars = |method, args: &[AbiValue]| {
            node.insert(AccountBlock {
                address: g::USER1.address,
                to_address: PILLAR_CONTRACT,
                token_standard: ZNN_TOKEN_STANDARD,
                data: ABI_PILLARS.pack_method(method, args).unwrap(),
                ..AccountBlock::default()
            });
        };
        // The proof of tick t is the last momentum of tick t - 2.
        let pay = |amount| node.send(g::USER1.address, g::USER2.address, amount);
        pay(1);
        node.z.insert_momentums_to(35);
        let pillar = AbiValue::String(g::PILLAR2_NAME.into());
        to_pillars(DELEGATE_METHOD_NAME, &[pillar]);
        node.z.insert_momentums_to(65);
        pay(1000);
        node.z.insert_momentums_to(95);
        to_pillars(UNDELEGATE_METHOD_NAME, &[]);
        node.z.insert_momentums_to(155);
        let fork = node.frontier();
        pay(1000);
        node.z.insert_momentums_to(245);
        node.settle();

        let start = || chain.momentum_pool().bootstrap_indexes().unwrap();
        let new = || ElectionManager::new(chain.clone(), new_in_memory_consensus_db(8, 8));
        let of_ticks = |store: &dyn ConsensusMomentumStore| {
            let mut sum: HashMap<String, _> = HashMap::new();
            for tick in 0..TICKS {
                for detail in new().delegations_by_tick_at(Some(store), tick).unwrap() {
                    let name = detail.delegation.name.clone();
                    sum.entry(name)
                        .and_modify(|all: &mut PillarDelegationDetail| all.merge(&detail))
                        .or_insert(detail);
                }
            }
            sum.values_mut().for_each(|all| all.reduce(TICKS as i64));
            sum
        };
        let of_epoch =
            |store: &dyn ConsensusMomentumStore| new().epoch_delegations_at(Some(store), 0, TICKS);
        let of_a_request = ConsensusChain::get_frontier_momentum_store(&*chain).unwrap();
        let of_the_vm = chain.get_momentum_store(node.frontier()).unwrap();

        start();
        let expected = of_ticks(&*of_a_request);
        let user1 = |name: &str| expected[name].backers.get(&g::USER1.address);
        assert!(user1(g::PILLAR1_NAME).is_some() && user1(g::PILLAR2_NAME).is_some());
        assert_eq!(of_epoch(&*of_a_request).unwrap().unwrap(), expected);
        assert_eq!(of_epoch(&of_the_vm).unwrap().unwrap(), expected);

        // With another branch in its place, the view still has its own momentums. The momentum
        // alone does not, and gets none of the other ones.
        node.roll_back_to(fork);
        pay(5000);
        node.z.insert_momentums_to(250);
        node.settle();
        start();
        assert_eq!(of_epoch(&*of_a_request).unwrap().unwrap(), expected);
        assert!(matches!(
            of_epoch(&of_the_vm),
            Err(ConsensusError::MissingProofMomentumStoreForTick { tick: 7, .. })
        ));
    });
}

/// A request that has ended has no answer, although the store that it has pinned has one.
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
/// confirmations.
#[test]
fn an_unconfirmed_block_has_no_confirmations() {
    staged_and_durable(|node| {
        let (method, params) = (
            "ledger.getUnconfirmedBlocksByAddress",
            json!([g::USER1.address, 0, 10]),
        );
        for moment in [Moment::Before, Moment::After] {
            node.send(g::USER1.address, g::USER2.address, 1);
            assert_eq!(node.ask(method, &params)["count"], 1);
            let during = node.ask_during(moment, Writer::insert_momentum, method, &params);
            assert_eq!(during["count"], 0, "{moment:?}: {during}");
        }
    });
}

/// go-zenon-v1 `getUnconfirmedBlocksByAddress` and `getFrontierAccountBlock` pin the frontier and
/// ask the pool after that. A rollback in between gives a block back to the pool, or takes the
/// newest one away, and the confirmations are those of the frontier from before it.
#[test]
fn what_the_pool_has_after_a_rollback_is_confirmed_as_before_it() {
    staged_and_durable(|node| {
        let user = json!([g::USER1.address]);
        let (target, block) = before_a_rollback(node);
        let newest = "ledger.getFrontierAccountBlock";
        let rollback = move |writer: &Writer| writer.roll_back_to(target);
        let mut during = node.ask_during(Moment::After, rollback, newest, &user);
        let mut after = node.ask(newest, &user);
        assert_ne!(after["hash"], json!(block.hash));
        for (answer, confirmations) in [(&mut during, 3), (&mut after, 2)] {
            let count = &mut answer["confirmationDetail"]["numConfirmations"];
            assert_eq!(count.take(), confirmations);
        }
        assert_eq!(during, after);

        send_both(node);
        let confirmed = node.ask("ledger.getAccountBlockByHash", &json!([block.hash]));
        assert_eq!(confirmed["confirmationDetail"]["numConfirmations"], 1);
        let rollback = move |writer: &Writer| {
            writer.roll_back_to(target);
            writer.send(g::USER1.address, g::USER2.address, 1);
        };
        let (pending, params) = (
            "ledger.getUnconfirmedBlocksByAddress",
            json!([g::USER1.address, 0, 10]),
        );
        let during = node.ask_during(Moment::After, rollback, pending, &params);
        assert_eq!(during["count"], 1);
        assert_eq!(during["list"], json!([confirmed]));
        let after = node.ask(pending, &params);
        assert_eq!(after["list"][0]["hash"], json!(block.hash));
        assert_eq!(after["list"][0]["confirmationDetail"], Value::Null);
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
