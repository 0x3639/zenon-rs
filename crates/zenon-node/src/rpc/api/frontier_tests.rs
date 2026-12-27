//! Everything an answer says is from one frontier, also when momentums come while it is put
//! together: each method of go-zenon-v1 `internal/rpc` reads one pinned `MomentumStore`, and lays
//! the pending blocks over it (`AccountPool.FrontierAccountStoreOverMomentumStoreErr`).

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
use zenon_nom::{AccountBlock, BLOCK_TYPE_USER_SEND};

use crate::rpc::get_public_apis;
use crate::rpc::server::{RpcContext, Server};
use crate::zenon::mock::{new_mock_zenon, MockZenon, MockZenonImpl, SKIP_VM_CHANGES};
use crate::zenon::Zenon;

struct Node {
    z: Arc<MockZenonImpl>,
    hooks: Arc<ChainTestHooks>,
    server: Arc<Server>,
    runtime: Runtime,
}

impl Node {
    fn new() -> Self {
        let z = new_mock_zenon();
        let hooks = ChainTestHooks::new();
        z.chain().set_test_hooks(Arc::clone(&hooks));
        let server = Server::new();
        for api in get_public_apis(&(Arc::clone(&z) as Arc<dyn Zenon>), None) {
            let service = api.service.as_ref();
            server.register_name(&api.namespace, service).unwrap();
        }
        Self {
            z,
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
        change: impl FnOnce(&MockZenonImpl) + Send + 'static,
        read: impl FnOnce() -> T,
    ) -> T {
        let z = Arc::clone(&self.z);
        let (done, is_done) = std::sync::mpsc::channel();
        self.hooks.interrupt_frontier_store(moment, move || {
            change(&z);
            done.send(()).unwrap();
        });
        let answer = read();
        is_done.try_recv().expect("the frontier was not pinned");
        answer
    }

    fn ask_during(
        &self,
        moment: Moment,
        change: impl FnOnce(&MockZenonImpl) + Send + 'static,
        method: &str,
        params: &Value,
    ) -> Value {
        self.during(moment, change, || self.ask(method, params))
    }

    fn frontier(&self) -> HashHeight {
        let store = self.z.chain().get_frontier_momentum_store().unwrap();
        store.identifier().unwrap()
    }

    fn roll_back_to(z: &MockZenonImpl, target: HashHeight) {
        let chain = z.chain();
        let insert = chain.acquire_insert("rollback");
        chain.rollback_to(&insert, target).unwrap();
    }
}

impl Drop for Node {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            self.z.stop_panic();
        }
    }
}

fn send(z: &MockZenonImpl, from: Address, to: Address, amount: i64) -> AccountBlock {
    let block = AccountBlock {
        address: from,
        to_address: to,
        token_standard: ZNN_TOKEN_STANDARD,
        amount: WireInt::from(amount),
        ..AccountBlock::default()
    };
    z.insert_send_block(block, None, SKIP_VM_CHANGES).unwrap()
}

fn fuse_for(beneficiary: Address) -> AccountBlock {
    AccountBlock {
        address: g::USER2.address,
        to_address: PLASMA_CONTRACT,
        token_standard: QSR_TOKEN_STANDARD,
        amount: WireInt::from(10 * g::ZEXP),
        data: ABI_PLASMA
            .pack_method(FUSE_METHOD_NAME, &[AbiValue::Address(beneficiary)])
            .unwrap(),
        ..AccountBlock::default()
    }
}

/// Changes what every reader below says: USER1's blocks, balance and fused QSR, the supply of ZNN,
/// and a pillar.
fn change_everything(z: &MockZenonImpl, percentage: u8) {
    send(z, g::USER1.address, g::USER2.address, 1);
    let burn = AccountBlock {
        address: g::USER1.address,
        to_address: TOKEN_CONTRACT,
        token_standard: ZNN_TOKEN_STANDARD,
        amount: WireInt::from(1_i64),
        data: ABI_TOKEN.pack_method(BURN_METHOD_NAME, &[]).unwrap(),
        ..AccountBlock::default()
    };
    let args = [
        AbiValue::String(g::PILLAR1_NAME.into()),
        AbiValue::Address(g::PILLAR1.address),
        AbiValue::Address(g::PILLAR1.address),
        AbiValue::Uint8(percentage),
        AbiValue::Uint8(100),
    ];
    let update = AccountBlock {
        address: g::PILLAR1.address,
        to_address: PILLAR_CONTRACT,
        data: ABI_PILLARS
            .pack_method(UPDATE_PILLAR_METHOD_NAME, &args)
            .unwrap(),
        ..AccountBlock::default()
    };
    for block in [burn, fuse_for(g::USER1.address), update] {
        z.insert_send_block(block, None, SKIP_VM_CHANGES).unwrap();
    }
    // The second one has the receives of the contracts.
    z.insert_new_momentum();
    z.insert_new_momentum();
}

#[test]
fn an_answer_is_from_before_or_after_the_momentums_in_between() {
    let node = Node::new();
    let user = g::USER1.address;
    let block = send(&node.z, user, g::USER2.address, 1);
    change_everything(&node.z, 1);
    let readers = [
        ("ledger.getAccountBlockByHash", json!([block.hash])),
        ("ledger.getAccountBlocksByHeight", json!([user, 1, 100])),
        ("ledger.getAccountBlocksByPage", json!([user, 0, 100])),
        ("ledger.getAccountInfoByAddress", json!([user])),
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
            let change = move |z: &MockZenonImpl| change_everything(z, percentage);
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
}

/// The same when the last momentum is taken back.
#[test]
fn an_answer_is_from_before_or_after_a_rollback_in_between() {
    let node = Node::new();
    let user = g::USER1.address;
    // The others have more fused than an account can use.
    let poor = g::USER6.address;
    let fuse = fuse_for(poor);
    node.z
        .insert_send_block(fuse, None, SKIP_VM_CHANGES)
        .unwrap();
    node.z.insert_new_momentum();
    node.z.insert_new_momentum();
    let target = node.frontier();
    let send_both = || {
        let block = send(&node.z, user, g::USER2.address, 1);
        send(&node.z, poor, g::USER2.address, 0);
        node.z.insert_new_momentum();
        block
    };
    let block = send_both();
    let readers = [
        ("ledger.getAccountBlockByHash", json!([block.hash])),
        ("ledger.getAccountBlocksByHeight", json!([user, 1, 100])),
        ("ledger.getAccountBlocksByPage", json!([user, 0, 100])),
        ("ledger.getAccountInfoByAddress", json!([user])),
        ("embedded.pillar.getDelegatedPillar", json!([user])),
        ("embedded.plasma.get", json!([poor])),
        (
            "embedded.plasma.getRequiredPoWForAccountBlock",
            json!([{ "address": poor, "blockType": 2, "toAddress": user }]),
        ),
    ];
    let mut mixed = Vec::new();
    for (method, params) in &readers {
        let before = node.ask(method, params);
        let change = move |z: &MockZenonImpl| Node::roll_back_to(z, target);
        let during = node.ask_during(Moment::After, change, method, params);
        let after = node.ask(method, params);
        // The plasma that a block used is given back with its confirmation, and with its removal.
        assert_eq!(before == after, method.contains("plasma"), "{method}");
        if during != before && during != after {
            mixed.push(method);
        }
        send_both();
    }
    assert_eq!(mixed, Vec::<&&str>::new());
}

fn issue_token(z: &MockZenonImpl) -> ZenonTokenStandard {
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
    let issue = AccountBlock {
        address: g::USER1.address,
        to_address: TOKEN_CONTRACT,
        token_standard: ZNN_TOKEN_STANDARD,
        amount: WireInt::from_u256(TOKEN_ISSUE_AMOUNT),
        data: ABI_TOKEN.pack_method(ISSUE_METHOD_NAME, &args).unwrap(),
        ..AccountBlock::default()
    };
    let issue = z.insert_send_block(issue, None, SKIP_VM_CHANGES).unwrap();
    z.insert_new_momentum();
    z.insert_new_momentum();
    ZenonTokenStandard::new(&[issue.hash.bytes()])
}

/// A published block is judged on the tokens of the frontier that gave the chain id
/// (`publishRawTransactionAttempt`).
#[test]
fn a_published_block_is_judged_on_one_frontier() {
    let node = Node::new();
    // The same steps on another chain tell which token there will be.
    let token = issue_token(&Node::new().z);
    let block = AccountBlock {
        block_type: BLOCK_TYPE_USER_SEND,
        address: g::USER1.address,
        to_address: g::USER2.address,
        token_standard: token,
        ..AccountBlock::default()
    };
    let publish = || node.reply("ledger.publishRawTransaction", &json!([block]));
    let issue = move |z: &MockZenonImpl| assert_eq!(issue_token(z), token);
    let during = node.during(Moment::After, issue, publish);
    assert_eq!(during["error"]["message"], "data non existent");
    let after = publish();
    let refusal = after["error"]["message"].as_str().unwrap();
    assert_ne!(refusal, "data non existent");
}

/// A block that a momentum takes from the pool is not listed as an unconfirmed one with its
/// confirmations.
#[test]
fn an_unconfirmed_block_has_no_confirmations() {
    let node = Node::new();
    let (method, params) = (
        "ledger.getUnconfirmedBlocksByAddress",
        json!([g::USER1.address, 0, 10]),
    );
    for moment in [Moment::Before, Moment::After] {
        send(&node.z, g::USER1.address, g::USER2.address, 1);
        assert_eq!(node.ask(method, &params)["count"], 1);
        let change = |z: &MockZenonImpl| z.insert_new_momentum();
        let during = node.ask_during(moment, change, method, &params);
        assert_eq!(during["count"], 0, "{moment:?}: {during}");
    }
}

/// The newest block of an account, and the plasma that its blocks used, are those of the pool at
/// the moment, as in go-zenon-v1 (`getFrontierAccountBlock`, `queryUsedChainPlasmaDelta`). What is
/// said about them is from the frontier: a block that came later has no confirmations, and has used
/// plasma.
#[test]
fn the_newest_block_and_the_used_plasma_are_from_the_pool() {
    let node = Node::new();
    let user = g::USER1.address;
    let sent = |z: &MockZenonImpl| {
        send(z, g::USER1.address, g::USER2.address, 1);
        z.insert_new_momentum();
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
}

/// The fused QSR, too, is that of the frontier.
#[test]
fn fused_qsr_is_from_the_frontier() {
    let node = Node::new();
    let user = g::USER6.address;
    let (method, params) = ("embedded.plasma.get", json!([user]));
    let before = node.ask(method, &params);
    let fuse = move |z: &MockZenonImpl| {
        z.insert_send_block(fuse_for(user), None, SKIP_VM_CHANGES)
            .unwrap();
        z.insert_new_momentum();
        z.insert_new_momentum();
    };
    let during = node.ask_during(Moment::After, fuse, method, &params);
    let after = node.ask(method, &params);
    for field in ["qsrAmount", "maxPlasma"] {
        assert_ne!(before[field], after[field]);
        assert_eq!(during[field], before[field], "{field}");
    }
}
