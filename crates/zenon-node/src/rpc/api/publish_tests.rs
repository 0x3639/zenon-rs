//! `ledger.publishRawTransaction` against go-zenon-v1 `internal/rpc/api_ledger.go`, including
//! `internal/rpc/publish_reorg_fence_test.go`.

use std::fmt;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::thread::{self, Scope, ScopedJoinHandle};
use std::time::{Duration, Instant};

use zenon_abi::abi::AbiValue;
use zenon_abi::constants::TOKEN_ISSUE_AMOUNT;
use zenon_abi::definition::{
    Spork, ABI_SPORK, ABI_TOKEN, ISSUE_METHOD_NAME, SPORK_ACTIVATE_METHOD_NAME,
    SPORK_CREATE_METHOD_NAME,
};
use zenon_chain::test_hooks::ChainTestHooks;
use zenon_chain::{Chain, ChainError, MomentumEventListener};
use zenon_common::cancel::CancellationToken;
use zenon_common::math::{WireInt, I512};
use zenon_common::params::{ProtocolParams, SporkKind};
use zenon_common::sync::Mutex;
use zenon_common::types::{
    Hash, HashHeight, ZenonTokenStandard, PLASMA_CONTRACT, SPORK_CONTRACT, TOKEN_CONTRACT,
    ZNN_TOKEN_STANDARD,
};
use zenon_consensus::Consensus;
use zenon_genesis::mock as g;
use zenon_nom::{
    encode_account_blocks, AccountBlock as NomAccountBlock, DetailedMomentum, MomentumTransaction,
    BLOCK_TYPE_CONTRACT_SEND, BLOCK_TYPE_USER_SEND,
};
use zenon_p2p::discover::NodeId;
use zenon_p2p::{Cap, DiscReason, Msg, MsgReader, MsgWriter, RemoteAddr};
use zenon_pillar::Manager as PillarManager;
use zenon_protocol::peer::Peer;
use zenon_protocol::{
    new_chain_bridge, Broadcaster, ChainBridgeImpl, ChainManager, ProtocolManager, STATUS_MSG,
    TX_MSG,
};
use zenon_store::Patch;
use zenon_vm::verifier::{new_verifier_with_params, Verifier};
use zenon_vm::{canonical_base_plasma_with_params, SignFunc, Supervisor, VmExecError};

use crate::rpc::api::block_param::parse_block_param;
use crate::rpc::api::ledger::{LedgerApi, MAX_PARKED_PUBLISHES};
use crate::rpc::api::ledger_types::AccountBlock;
use crate::rpc::server::{RpcContext, Server};
use crate::zenon::mock::{
    new_mock_zenon, new_mock_zenon_with_params, MockZenon, MockZenonImpl, SKIP_VM_CHANGES,
};
use crate::zenon::{Zenon, ZenonConfig, ZenonError};
use crate::BoxFuture;

const REORG_IN_PROGRESS: &str =
    "-32000 chain: account-block admission overlapped an in-flight momentum reorg; retry";

/// A signed ZNN send that extends `from`'s chain, as a wallet would submit it.
fn signed_send(z: &MockZenonImpl, from: &g::MockKeyPair, amount: u64) -> NomAccountBlock {
    let mut template = NomAccountBlock {
        block_type: BLOCK_TYPE_USER_SEND,
        address: from.address,
        to_address: g::USER2.address,
        token_standard: ZNN_TOKEN_STANDARD,
        amount: WireInt::from_u64(amount),
        ..Default::default()
    };
    let key = from.clone();
    let sign: Box<SignFunc> =
        Box::new(move |data| Ok((key.sign(data).to_vec(), key.address, key.public.to_vec())));
    z.supervisor()
        .generate_from_template(&mut template, Some(&*sign))
        .unwrap()
        .block
}

/// `block` with `change` made to it, signed again.
fn altered(
    block: &NomAccountBlock,
    from: &g::MockKeyPair,
    change: impl FnOnce(&mut NomAccountBlock),
) -> NomAccountBlock {
    let mut block = block.copy();
    change(&mut block);
    block.hash = block.compute_hash();
    block.signature = from.sign(block.hash.bytes()).to_vec();
    block
}

fn ledger(z: &Arc<MockZenonImpl>) -> LedgerApi {
    LedgerApi::new(Arc::clone(z) as Arc<dyn Zenon>)
}

fn publish(ledger: &LedgerApi, block: &NomAccountBlock) -> Result<(), String> {
    ledger
        .publish_raw_transaction(&CancellationToken::new(), block)
        .map_err(|err| format!("{} {err}", err.code()))
}

fn pending(chain: &Chain, block: &NomAccountBlock) -> usize {
    chain
        .get_uncommitted_account_blocks_by_address(block.address)
        .iter()
        .filter(|pending| pending.hash == block.hash)
        .count()
}

fn frontier(chain: &Chain) -> HashHeight {
    chain
        .get_frontier_momentum_store()
        .unwrap()
        .identifier()
        .unwrap()
}

/// What the protocol of `z` works on, and the fatal errors it ends with.
fn bridge_of(z: &Arc<MockZenonImpl>) -> (ChainBridgeImpl, Receiver<String>) {
    let params = z.params();
    let verifier = new_verifier_with_params(
        z.chain(),
        Some(z.consensus()),
        Arc::new(move |chain, block| {
            canonical_base_plasma_with_params(chain.unwrap(), block, Arc::clone(&params))
                .map_err(VmExecError::into_verifier_error)
        }),
        z.params(),
    );
    let (fatal, stopped) = mpsc::channel();
    let halted = fatal.clone();
    z.chain()
        .on_halt(move |_, err| halted.send(err.to_string()).unwrap());
    let bridge = new_chain_bridge(
        z.chain(),
        z.consensus(),
        Arc::new(verifier),
        z.supervisor(),
        Arc::new(move |_, err| fatal.send(err.to_string()).unwrap()),
    );
    (bridge, stopped)
}

/// Runs `during` in a reorg that has removed everything above `target` and then fails, so that
/// the same momentums come back.
fn failed_reorg<T>(chain: &Chain, target: HashHeight, during: impl FnOnce() -> T) -> T {
    let insert = chain.acquire_insert("failed reorg");
    let removed = chain.capture_branch_above(&insert, target).unwrap();
    chain.rollback_to(&insert, target).unwrap();
    let res = during();
    for momentum in removed {
        chain
            .add_momentum_transaction(
                &insert,
                MomentumTransaction::new(momentum.detailed.momentum, momentum.changes),
            )
            .unwrap();
    }
    insert.unlock();
    res
}

/// Waits until `n` publishes wait for the running reorg, `publish` among them.
fn wait_until_parked<T>(chain: &Chain, n: usize, publish: &ScopedJoinHandle<'_, T>) {
    while chain.account_pool().admissions_waiting_on_reorg() < n {
        assert!(!publish.is_finished(), "answered in the middle of a reorg");
        thread::yield_now();
    }
}

/// A node that counts how often its protocol manager, if it has one, was asked for.
struct CountsRelays {
    node: Arc<MockZenonImpl>,
    relays: AtomicUsize,
    protocol: Option<Arc<ProtocolManager>>,
}

impl Zenon for CountsRelays {
    fn protocol(&self) -> Option<Arc<ProtocolManager>> {
        self.relays.fetch_add(1, Ordering::SeqCst);
        self.protocol.clone()
    }

    fn init(&self) -> Result<(), ZenonError> {
        self.node.init()
    }
    fn start(&self) -> Result<(), ZenonError> {
        self.node.start()
    }
    fn stop(&self) -> BoxFuture<'_, Result<(), ZenonError>> {
        self.node.stop()
    }
    fn chain(&self) -> Arc<Chain> {
        self.node.chain()
    }
    fn consensus(&self) -> Arc<dyn Consensus> {
        self.node.consensus()
    }
    fn verifier(&self) -> Option<Arc<dyn Verifier>> {
        self.node.verifier()
    }
    fn producer(&self) -> Option<Arc<dyn PillarManager>> {
        self.node.producer()
    }
    fn config(&self) -> Option<&ZenonConfig> {
        self.node.config()
    }
    fn broadcaster(&self) -> Arc<dyn Broadcaster> {
        self.node.broadcaster()
    }
    fn supervisor(&self) -> Arc<Supervisor> {
        self.node.supervisor()
    }
    fn params(&self) -> Arc<ProtocolParams> {
        self.node.params()
    }
}

/// Peers get a published block once, and a refused one never.
#[test]
fn only_a_block_that_entered_the_pool_is_relayed() {
    let node = new_mock_zenon();
    let z = Arc::new(CountsRelays {
        node: Arc::clone(&node),
        relays: AtomicUsize::new(0),
        protocol: None,
    });
    let ledger = LedgerApi::new(Arc::clone(&z) as Arc<dyn Zenon>);
    let block = signed_send(&node, &g::USER1, 100);
    let refused = altered(&block, &g::USER1, |block| {
        block.amount = WireInt::from(-1_i64);
    });

    publish(&ledger, &refused).unwrap_err();
    assert_eq!(z.relays.load(Ordering::SeqCst), 0);
    for _ in 0..2 {
        publish(&ledger, &block).unwrap();
        assert_eq!(z.relays.load(Ordering::SeqCst), 1);
    }
    node.stop_panic();
}

#[derive(Debug)]
struct Listener;

impl fmt::Display for Listener {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("listener")
    }
}

impl zenon_p2p::Peer for Listener {
    fn id(&self) -> NodeId {
        NodeId([1; 64])
    }
    fn name(&self) -> String {
        "listener".into()
    }
    fn caps(&self) -> Vec<Cap> {
        Vec::new()
    }
    fn remote_addr(&self) -> RemoteAddr {
        RemoteAddr::Custom {
            network: "tcp".into(),
            addr: "0.0.0.0:0".into(),
        }
    }
    fn disconnect(&self, _reason: DiscReason) {}
}

/// Peers get a block as the client handed it in. The plasma numbers in it are not under its hash,
/// and most clients leave them at zero; the node puts its own only on the block in its pool
/// (`DisseminateBlock`).
#[tokio::test]
async fn a_published_block_is_relayed_as_the_client_sent_it() {
    let node = new_mock_zenon();
    let (bridge, _stopped) = bridge_of(&node);
    let protocol = ProtocolManager::new(1, 100, Arc::new(bridge));
    let ledger = LedgerApi::new(Arc::new(CountsRelays {
        node: Arc::clone(&node),
        relays: AtomicUsize::new(0),
        protocol: Some(Arc::clone(&protocol)),
    }));

    let (remote, local) = zenon_p2p::msg_pipe();
    let peer = Arc::new(Peer::new(61, 100, Arc::new(Listener), local));
    let served = tokio::spawn({
        let protocol = Arc::clone(&protocol);
        async move { protocol.handle(peer).await }
    });
    let next = |code: u64| {
        let remote = Arc::clone(&remote);
        let message = async move {
            loop {
                let mut message = remote.read_msg().await.unwrap();
                let payload = message.payload.read_all();
                if message.code == code {
                    break payload;
                }
            }
        };
        async move { tokio::time::timeout(LONG, message).await.expect("not sent") }
    };
    let status = next(STATUS_MSG).await;
    let status = Msg::with_declared_size(STATUS_MSG, status.len() as u32, status);
    remote.write_msg(status).await.unwrap();
    while protocol.peers().is_empty() {
        assert!(!served.is_finished(), "refused");
        tokio::time::sleep(Duration::from_millis(1)).await;
    }

    for (from, plasma) in [(&g::USER1, 0), (&g::USER2, 21_000), (&g::USER3, u64::MAX)] {
        let mut block = signed_send(&node, from, 100);
        block.base_plasma = plasma;
        block.total_plasma = plasma;
        publish(&ledger, &block).unwrap();
        let sent = encode_account_blocks(std::slice::from_ref(&block)).unwrap();
        assert_eq!(next(TX_MSG).await, sent, "{plasma}");
        let pending = node
            .chain()
            .get_uncommitted_account_blocks_by_address(block.address);
        assert_eq!(pending[0].base_plasma, 21_000);
    }
    remote.close();
    served.await.unwrap().unwrap_err();
    protocol.stop().await;
    node.stop_panic();
}

/// A client that submits a block again is told that all is well.
#[test]
fn block_already_in_the_pool_is_accepted_without_inserting_it_again() {
    let z = new_mock_zenon();
    let block = signed_send(&z, &g::USER1, 100);
    for _ in 0..2 {
        publish(&ledger(&z), &block).unwrap();
        assert_eq!(pending(&z.chain(), &block), 1);
    }
    assert_eq!(z.chain().get_all_uncommitted_account_blocks().len(), 1);
    z.stop_panic();
}

#[test]
fn refusals_come_in_the_order_and_words_of_go_zenon_v1() {
    let z = new_mock_zenon();
    let good = signed_send(&z, &g::USER1, 100);
    let refused = |change: &dyn Fn(&mut NomAccountBlock)| {
        publish(&ledger(&z), &altered(&good, &g::USER1, change)).unwrap_err()
    };
    let unknown = ZenonTokenStandard([9; 10]);

    let everything_wrong = |block: &mut NomAccountBlock| {
        block.block_type = BLOCK_TYPE_CONTRACT_SEND;
        block.token_standard = unknown;
        block.address = PLASMA_CONTRACT;
        block.chain_identifier = 7;
    };
    assert_eq!(
        refused(&everything_wrong),
        "-32000 the block has a different network Id (7) from the node (100)"
    );
    assert_eq!(
        refused(&|block| {
            everything_wrong(block);
            block.chain_identifier = good.chain_identifier;
        }),
        "-32000 cannot publish a block for an embedded contract address"
    );
    assert_eq!(
        refused(&|block| {
            block.block_type = BLOCK_TYPE_CONTRACT_SEND;
            block.token_standard = unknown;
        }),
        "-32000 data non existent"
    );
    assert_eq!(
        refused(&|block| {
            block.block_type = BLOCK_TYPE_CONTRACT_SEND;
            block.amount = WireInt::from(-1_i64);
        }),
        "-32000 can't apply BlockTypeContractSend"
    );
    assert_eq!(
        refused(&|block| {
            block.amount = WireInt::from(-1_i64);
            block.chain_identifier = 0;
        }),
        "-32000 momentum chain-identifier is missing"
    );
    assert_eq!(
        refused(&|block| {
            block.amount = WireInt::from(-1_i64);
            block.descendant_blocks = vec![good.copy()].into();
        }),
        "-32000 account-block amount can't be negative"
    );
    assert_eq!(
        refused(&|block| block.momentum_acknowledged.hash = good.hash),
        "-32000 account-block momentum-acknowledged points to missing momentum"
    );
    let err = parse_block_param(b"null").unwrap_err();
    assert_eq!(err.to_string(), "account block must not be null");
    assert_eq!(err.code(), -32000);
    z.stop_panic();
}

/// The spork whose enforcement the acknowledged momentum predates is named.
#[test]
fn stale_acknowledgement_names_the_spork() {
    let create = |z: &MockZenonImpl| {
        z.insert_send_block(
            NomAccountBlock {
                address: g::SPORK.address,
                to_address: SPORK_CONTRACT,
                data: ABI_SPORK
                    .pack_method(
                        SPORK_CREATE_METHOD_NAME,
                        &[
                            AbiValue::String("dynamic-plasma".into()),
                            AbiValue::String("Enable Dynamic Plasma".into()),
                        ],
                    )
                    .unwrap(),
                ..Default::default()
            },
            None,
            SKIP_VM_CHANGES,
        )
        .unwrap()
        .hash
    };
    let probe = new_mock_zenon();
    let id = create(&probe);
    probe.stop_panic();

    let z = new_mock_zenon_with_params(
        ProtocolParams::alphanet().with_spork_override(SporkKind::DynamicPlasma, id),
    );
    assert_eq!(create(&z), id);
    z.insert_new_momentum();
    let before = signed_send(&z, &g::USER1, 100);
    z.insert_send_block(
        NomAccountBlock {
            address: g::SPORK.address,
            to_address: SPORK_CONTRACT,
            data: ABI_SPORK
                .pack_method(SPORK_ACTIVATE_METHOD_NAME, &[AbiValue::Hash(id)])
                .unwrap(),
            ..Default::default()
        },
        None,
        SKIP_VM_CHANGES,
    );
    z.insert_momentums_to(20);
    assert_eq!(z.chain().spork_index().enforced_spork_ids_at(20), vec![id]);

    let text = format!(
        "-32000 account-block momentum-acknowledged predates a spork enforced at the frontier \
         momentum (spork {id})"
    );
    assert_eq!(publish(&ledger(&z), &before).unwrap_err(), text);

    // While momentums are inserted the index is ahead of the published frontier, or on another
    // branch, which may enforce another spork.
    let unpublished = Spork {
        id: Hash::new(b"unpublished"),
        activated: true,
        enforcement_height: 20,
        ..Default::default()
    };
    let mut patch = Patch::new();
    let mut key = vec![3];
    key.extend_from_slice(SPORK_CONTRACT.bytes());
    key.extend_from_slice(&[4, 1]);
    key.extend_from_slice(unpublished.id.bytes());
    patch.put(&key, &unpublished.data());
    let chain = z.chain();
    let index = chain.spork_index();
    index.apply_patch(21, &patch).unwrap();
    assert_eq!(index.frontier_height(), 21);
    assert_eq!(publish(&ledger(&z), &before).unwrap_err(), text);
    z.stop_panic();
}

/// `TestPublishRawTransactionReorgFenceRetriesStateDependentChecks`: a token whose issuance is
/// rolled back for the moment is not reported as unknown.
#[test]
fn publish_during_a_reorg_is_judged_on_the_chain_after_it() {
    let z = new_mock_zenon();
    let chain = z.chain();
    z.insert_momentums_to(3);
    let fork = frontier(&chain);
    let issue = z
        .insert_send_block(
            NomAccountBlock {
                address: g::USER1.address,
                to_address: TOKEN_CONTRACT,
                token_standard: ZNN_TOKEN_STANDARD,
                amount: WireInt::from_u256(TOKEN_ISSUE_AMOUNT),
                data: ABI_TOKEN
                    .pack_method(
                        ISSUE_METHOD_NAME,
                        &[
                            AbiValue::String("Fence".into()),
                            AbiValue::String("FNC".into()),
                            AbiValue::String("fence.test".into()),
                            AbiValue::BigInt(I512::from(100_i64)),
                            AbiValue::BigInt(I512::from(1000_i64)),
                            AbiValue::Uint8(1),
                            AbiValue::Bool(true),
                            AbiValue::Bool(true),
                            AbiValue::Bool(false),
                        ],
                    )
                    .unwrap(),
                ..Default::default()
            },
            None,
            SKIP_VM_CHANGES,
        )
        .unwrap();
    z.insert_momentums_to(6);
    let block = altered(&signed_send(&z, &g::USER3, 0), &g::USER3, |block| {
        block.token_standard = ZenonTokenStandard::new(&[issue.hash.bytes()]);
    });

    let ledger = ledger(&z);
    thread::scope(|scope| {
        let published = failed_reorg(&chain, fork, || {
            let published = scope.spawn(|| publish(&ledger, &block));
            wait_until_parked(&chain, 1, &published);
            published
        });
        assert_eq!(published.join().unwrap(), Ok(()));
    });
    assert_eq!(pending(&chain, &block), 1);
    z.stop_panic();
}

/// `TestPublishRawTransactionSubmitTxJoinsEnclosingTicket`: a reorg that begins between the
/// checks of a publish and its insertion makes it start over.
#[test]
fn publish_overtaken_by_a_reorg_starts_over() {
    let z = new_mock_zenon();
    let chain = z.chain();
    let hooks = ChainTestHooks::new();
    chain.set_test_hooks(Arc::clone(&hooks));
    z.insert_momentums_to(3);
    let fork = frontier(&chain);
    z.insert_new_momentum();
    let block = signed_send(&z, &g::USER1, 5);
    hooks.reset_counts();

    let ledger = ledger(&z);
    thread::scope(|scope| {
        let insert = chain.acquire_insert("reorg");
        let published = scope.spawn(|| publish(&ledger, &block));
        while hooks.admissions_blocked() == 0 {
            assert!(!published.is_finished(), "inserted without the insert lock");
            thread::yield_now();
        }
        assert_eq!(chain.account_pool().admissions_waiting_on_reorg(), 0);

        let removed = chain.capture_branch_above(&insert, fork).unwrap();
        chain.rollback_to(&insert, fork).unwrap();
        wait_until_parked(&chain, 1, &published);
        for momentum in removed {
            chain
                .add_momentum_transaction(
                    &insert,
                    MomentumTransaction::new(momentum.detailed.momentum, momentum.changes),
                )
                .unwrap();
        }
        insert.unlock();
        assert_eq!(published.join().unwrap(), Ok(()));
    });
    assert_eq!(pending(&chain, &block), 1);
    z.stop_panic();
}

/// `TestPublishRawTransactionReorgFenceBoundedWaitAndParkSlots`, the slots.
#[test]
fn only_so_many_publishes_wait_for_a_reorg() {
    let z = new_mock_zenon();
    let chain = z.chain();
    z.insert_momentums_to(3);
    let blocks = [&g::USER1, &g::USER3, &g::USER4].map(|from| signed_send(&z, from, 1));

    let ledger = ledger(&z).with_publish_limits(Duration::from_secs(60), 2);
    let ledger = &ledger;
    thread::scope(|scope| {
        let parked = failed_reorg(&chain, frontier(&chain), || {
            let parked =
                [&blocks[0], &blocks[1]].map(|block| scope.spawn(|| publish(ledger, block)));
            wait_until_parked(&chain, 2, &parked[0]);
            assert_eq!(
                publish(ledger, &blocks[2]),
                Err(REORG_IN_PROGRESS.to_owned())
            );
            assert_eq!(chain.account_pool().admissions_waiting_on_reorg(), 2);
            parked
        });
        for published in parked {
            assert_eq!(published.join().unwrap(), Ok(()));
        }
    });
    assert_eq!(publish(ledger, &blocks[2]), Ok(()));
    assert_eq!(chain.get_all_uncommitted_account_blocks().len(), 3);
    z.stop_panic();
}

/// As many publishes as may wait for a reorg still leave a thread, for the next one to be refused
/// on at once.
#[test]
fn publishes_that_wait_do_not_keep_the_next_one_from_its_refusal() {
    let z = new_mock_zenon();
    let chain = z.chain();
    z.insert_momentums_to(3);
    let (first, other) = (signed_send(&z, &g::USER1, 1), signed_send(&z, &g::USER3, 1));
    let (first, other) = (&publish_request(&first), &publish_request(&other));
    let server = Server::new();
    let ledger = ledger(&z).with_publish_limits(LONG, MAX_PARKED_PUBLISHES);
    server.register_name("ledger", &ledger).unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let call = |request: &[u8]| {
        let answer = server.serve_single_request_bytes(RpcContext::default(), request);
        let answer = runtime.block_on(async { tokio::time::timeout(LONG / 3, answer).await });
        let answer = answer.expect("no thread is left").unwrap();
        String::from_utf8(answer).unwrap()
    };
    thread::scope(|scope| {
        let parked = failed_reorg(&chain, frontier(&chain), || {
            let parked: Vec<_> = (0..MAX_PARKED_PUBLISHES)
                .map(|_| scope.spawn(|| call(first)))
                .collect();
            wait_until_parked(&chain, MAX_PARKED_PUBLISHES, &parked[0]);
            let refused = call(other);
            assert!(refused.contains("overlapped an in-flight momentum reorg"));
            parked
        });
        for published in parked {
            assert!(published.join().unwrap().contains(r#""result":null"#));
        }
    });
    z.stop_panic();
}

/// `TestPublishRawTransactionReorgFenceBoundedWaitAndParkSlots`, the time.
#[test]
fn publish_gives_up_on_a_reorg_that_does_not_end() {
    let z = new_mock_zenon();
    let chain = z.chain();
    z.insert_momentums_to(3);
    let block = signed_send(&z, &g::USER1, 1);
    let ledger = ledger(&z).with_publish_limits(Duration::from_millis(50), 1);

    thread::scope(|scope| {
        failed_reorg(&chain, frontier(&chain), || {
            // Twice, as the slot has to be given back too.
            for _ in 0..2 {
                let published = Publishing::start(scope, || publish(&ledger, &block));
                assert_eq!(published.answer(), Err(REORG_IN_PROGRESS.to_owned()));
            }
            assert_eq!(chain.account_pool().admissions_waiting_on_reorg(), 0);
        });
    });
    assert_eq!(publish(&ledger, &block), Ok(()));
    z.stop_panic();
}

/// `ledger.publishRawTransaction` of `block` as a client sends it.
fn publish_request(block: &NomAccountBlock) -> Vec<u8> {
    let block = AccountBlock {
        block: block.copy(),
        ..Default::default()
    };
    let request = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "ledger.publishRawTransaction",
        "params": [block],
    });
    serde_json::to_vec(&request).unwrap()
}

/// `ledger.publishRawTransaction` as a client calls it; `cancel` fires when it disconnects.
fn call_publish(ledger: &LedgerApi, cancel: CancellationToken, block: &NomAccountBlock) {
    call_publish_within(Duration::ZERO, ledger, cancel, block);
}

/// The answer to a publish that has `timeout`, or as much time as it usually has if that is zero.
fn call_publish_within(
    timeout: Duration,
    ledger: &LedgerApi,
    cancel: CancellationToken,
    block: &NomAccountBlock,
) -> Vec<u8> {
    let server = Server::new();
    server.register_name("ledger", ledger).unwrap();
    server.set_request_timeout(timeout);
    let request = publish_request(block);
    tokio::runtime::Runtime::new()
        .unwrap()
        .block_on(server.serve_single_request_bytes(RpcContext::new(cancel), &request))
        .expect("a call gets an answer")
}

/// A publish on a thread of its own.
struct Publishing<'scope, T> {
    thread: ScopedJoinHandle<'scope, ()>,
    answer: Receiver<T>,
}

impl<'scope, T: Send + 'scope> Publishing<'scope, T> {
    fn start<'env>(
        scope: &'scope Scope<'scope, 'env>,
        publish: impl FnOnce() -> T + Send + 'scope,
    ) -> Self {
        let (done, answer) = mpsc::channel();
        let thread = scope.spawn(move || drop(done.send(publish())));
        Self { thread, answer }
    }

    /// Waits until the block passed its checks and found the insert lock taken.
    fn wait_until_blocked(&self, hooks: &ChainTestHooks) {
        while hooks.admissions_blocked() == 0 {
            assert!(!self.thread.is_finished(), "answered without the lock");
            thread::yield_now();
        }
    }

    /// The answer, which must not take until a wait of [`LONG`] is over.
    fn answer(&self) -> T {
        self.answer.recv_timeout(LONG / 3).expect("still waiting")
    }
}

const LONG: Duration = Duration::from_secs(60);

/// Whoever publishes and disconnects during a reorg makes room for others at once.
#[test]
fn publish_of_a_disconnected_client_stops_waiting() {
    let z = new_mock_zenon();
    let chain = z.chain();
    z.insert_momentums_to(3);
    let blocks = [&g::USER1, &g::USER3].map(|from| signed_send(&z, from, 1));
    let ledger = ledger(&z).with_publish_limits(LONG, 1);
    let ledger = &ledger;

    thread::scope(|scope| {
        let honest = failed_reorg(&chain, frontier(&chain), || {
            let cancel = CancellationToken::new();
            let (token, block) = (cancel.clone(), &blocks[0]);
            let gone = Publishing::start(scope, move || call_publish(ledger, token, block));
            wait_until_parked(&chain, 1, &gone.thread);
            assert_eq!(
                publish(ledger, &blocks[1]),
                Err(REORG_IN_PROGRESS.to_owned())
            );

            cancel.cancel();
            gone.answer();
            assert_eq!(chain.account_pool().admissions_waiting_on_reorg(), 0);
            let honest = scope.spawn(|| publish(ledger, &blocks[1]));
            wait_until_parked(&chain, 1, &honest);
            honest
        });
        assert_eq!(honest.join().unwrap(), Ok(()));
    });
    assert_eq!(pending(&chain, &blocks[0]), 0);
    z.stop_panic();
}

/// The answer names the reorg that the publish was waiting for (go-zenon-v1
/// `awaitAdmissionTicket`).
#[test]
fn publish_ends_when_the_time_of_its_call_is_up() {
    let z = new_mock_zenon();
    let chain = z.chain();
    z.insert_momentums_to(3);
    let block = signed_send(&z, &g::USER1, 1);
    let ledger = ledger(&z).with_publish_limits(LONG, 1);
    let (ledger, timeout, never) = (&ledger, Duration::from_secs(1), CancellationToken::new());
    thread::scope(|scope| {
        failed_reorg(&chain, frontier(&chain), || {
            let published = Publishing::start(scope, || {
                call_publish_within(timeout, ledger, never, &block)
            });
            wait_until_parked(&chain, 1, &published.thread);
            let answer: serde_json::Value = serde_json::from_slice(&published.answer()).unwrap();
            let error = &answer["error"];
            let error = format!("{} {}", error["code"], error["message"].as_str().unwrap());
            assert_eq!(
                error,
                format!("{REORG_IN_PROGRESS}\ncontext deadline exceeded")
            );
            assert_eq!(chain.account_pool().admissions_waiting_on_reorg(), 0);
        });
    });
    assert_eq!(pending(&chain, &block), 0);
    z.stop_panic();
}

/// A publish that ended before it had to wait has nothing to say about the reorg (go-zenon-v1
/// `admitAccountBlockTransactionWithGrace`).
#[test]
fn publish_whose_time_was_up_before_does_not_wait() {
    let z = new_mock_zenon();
    let chain = z.chain();
    let block = signed_send(&z, &g::USER1, 1);
    for expired in [true, false] {
        let ctx = RpcContext::default();
        let cancel = ctx.cancel.clone();
        let want = if expired {
            ctx.expire();
            "-32000 context deadline exceeded"
        } else {
            cancel.cancel();
            "-32000 context canceled"
        };
        let ledger = ledger(&z).with_context(ctx);
        let answer = failed_reorg(&chain, frontier(&chain), || {
            ledger.publish_raw_transaction(&cancel, &block)
        });
        let answer = answer.map_err(|err| format!("{} {err}", err.code()));
        assert_eq!(answer, Err(want.to_owned()));
    }
    z.stop_panic();
}

/// The time to wait covers the insert lock too, which an import of momentums may hold for long.
#[test]
fn publish_gives_up_on_an_insert_lock_that_stays_taken() {
    let z = new_mock_zenon();
    let chain = z.chain();
    let block = signed_send(&z, &g::USER1, 1);
    let ledger = ledger(&z).with_publish_limits(Duration::from_millis(50), 1);
    thread::scope(|scope| {
        let insert = chain.acquire_insert("import");
        let published = Publishing::start(scope, || publish(&ledger, &block));
        assert_eq!(published.answer(), Err(REORG_IN_PROGRESS.to_owned()));
        insert.unlock();
    });
    assert_eq!(publish(&ledger, &block), Ok(()));
    z.stop_panic();
}

#[test]
fn publish_of_a_disconnected_client_does_not_wait_for_the_insert_lock() {
    let z = new_mock_zenon();
    let chain = z.chain();
    let hooks = ChainTestHooks::new();
    chain.set_test_hooks(Arc::clone(&hooks));
    let block = signed_send(&z, &g::USER1, 1);
    let ledger = ledger(&z).with_publish_limits(LONG, 1);
    let (ledger, block) = (&ledger, &block);
    hooks.reset_counts();
    thread::scope(|scope| {
        let insert = chain.acquire_insert("import");
        let cancel = CancellationToken::new();
        let token = cancel.clone();
        let gone = Publishing::start(scope, move || call_publish(ledger, token, block));
        gone.wait_until_blocked(&hooks);
        cancel.cancel();
        gone.answer();
        insert.unlock();
    });
    assert_eq!(pending(&chain, block), 0);
    z.stop_panic();
}

/// A reorg or an import that is still going on does not keep a publish from ending with the
/// chain.
#[test]
fn stopping_the_chain_ends_waiting_publishes() {
    for in_a_reorg in [false, true] {
        let z = new_mock_zenon();
        let chain = z.chain();
        let hooks = ChainTestHooks::new();
        chain.set_test_hooks(Arc::clone(&hooks));
        z.insert_momentums_to(3);
        let block = signed_send(&z, &g::USER1, 1);
        let ledger = ledger(&z).with_publish_limits(LONG, 1);
        hooks.reset_counts();
        thread::scope(|scope| {
            let insert = chain.acquire_insert("import");
            if in_a_reorg {
                chain.rollback_to(&insert, frontier(&chain)).unwrap();
            }
            let published = Publishing::start(scope, || publish(&ledger, &block));
            if in_a_reorg {
                wait_until_parked(&chain, 1, &published.thread);
            } else {
                published.wait_until_blocked(&hooks);
            }
            chain.stop().unwrap();
            assert_eq!(
                published.answer(),
                Err("-32000 momentum pool closed".to_owned())
            );
            insert.unlock();
        });
    }
}

/// Holds up the first rollback until a publish waits for it.
struct WaitsForPublish {
    chain: Arc<Chain>,
    begun: Mutex<Option<Sender<()>>>,
}

impl MomentumEventListener for WaitsForPublish {
    fn insert_momentum(&self, _detailed: &DetailedMomentum) {}
    fn delete_momentum(&self, _detailed: &DetailedMomentum) {
        let Some(begun) = self.begun.lock().take() else {
            return;
        };
        begun.send(()).unwrap();
        let give_up = Instant::now() + LONG / 3;
        while self.chain.account_pool().admissions_waiting_on_reorg() == 0 {
            assert!(Instant::now() < give_up, "no publish is waiting");
            thread::yield_now();
        }
    }
}

/// `TestReorgAdmissionFenceRestoreFailurePoisonsAdmissions`: an import that can put back only
/// part of the old branch leaves a chain nothing may be published on.
#[test]
fn publish_is_refused_once_an_import_could_not_restore_the_old_branch() {
    let z = new_mock_zenon();
    let chain = z.chain();
    let hooks = ChainTestHooks::new();
    chain.set_test_hooks(Arc::clone(&hooks));
    z.insert_momentums_to(3);
    let fork = frontier(&chain);
    z.insert_send_block(signed_send(&z, &g::USER3, 1), None, SKIP_VM_CHANGES)
        .unwrap();
    z.insert_momentums_to(6);
    let theirs: Vec<_> = {
        let insert = chain.acquire_insert("take their branch");
        let theirs = chain.capture_branch_above(&insert, fork).unwrap();
        chain.rollback_to(&insert, fork).unwrap();
        theirs.into_iter().map(|m| Arc::new(m.detailed)).collect()
    };
    z.insert_momentums_to(5);
    let ours = frontier(&chain);
    let block = signed_send(&z, &g::USER1, 1);

    let (bridge, stopped) = bridge_of(&z);
    let (begun, reorg_begun) = mpsc::channel();
    let (ledger, block) = (ledger(&z).with_publish_limits(LONG, 1), &block);
    let ledger = &ledger;
    chain.register(Arc::new(WaitsForPublish {
        chain: z.chain(),
        begun: Mutex::new(Some(begun)),
    }));
    hooks.set_fail_after_commit_of(Some(theirs[0].momentum.hash));
    hooks.set_fail_commit_of(Some(ours.hash));

    let parked = thread::scope(|scope| {
        let published = Publishing::start(scope, move || {
            reorg_begun.recv_timeout(LONG / 3).unwrap();
            publish(ledger, block)
        });
        bridge.insert_chain(&theirs).1.unwrap();
        published.answer()
    });
    let lost = stopped.try_recv().expect("the node goes on");
    assert_eq!(frontier(&chain).height, ours.height - 1);

    let refused = parked.unwrap_err();
    assert!(
        refused.starts_with(
            "-32000 chain: account-block admissions halted after an unrecoverable momentum reorg \
             failure: chain: canonical state uncertain after failed rollback\n"
        ),
        "{refused}"
    );
    assert!(refused.contains(&lost), "{refused}");
    assert_eq!(publish(ledger, block), Err(refused));
    assert_eq!(pending(&chain, block), 0);
    z.stop_panic();
}

#[test]
fn publish_is_refused_once_a_reorg_failed_for_good() {
    let z = new_mock_zenon();
    let chain = z.chain();
    let block = signed_send(&z, &g::USER1, 1);
    let insert = chain.acquire_insert("reorg");
    chain.halt(&insert, &ChainError::Other("lost the old branch".into()));
    insert.unlock();
    assert_eq!(
        publish(&ledger(&z), &block).unwrap_err(),
        "-32000 chain: account-block admissions halted after an unrecoverable momentum reorg \
         failure: chain: canonical state uncertain after failed rollback\nlost the old branch"
    );
    z.stop_panic();
}
