//! Phase 6: a hostile peer. It opens a session of its own for every attack, once with `go1` and at
//! the same time with `rs1`, over `/znn/eth/1`. What a node sends in a session, to the byte, and
//! whether it ends the session has to be the same for both kinds. Then the same for raw bytes on
//! the TCP port of the P2P server.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use k256::ecdsa::SigningKey;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::sync::Notify;
use tokio::time::{timeout, Instant};
use zenon_common::crypto::{fill_random_bytes, sha3_256};
use zenon_common::encoding::hex::encode_hex;
use zenon_common::types::{pub_key_to_address, Hash, PLASMA_CONTRACT};
use zenon_node::BoxFuture;
use zenon_nom::{
    encode_account_blocks, encode_detailed_momentum, encode_detailed_momentums, AccountBlock,
    DetailedMomentum, Momentum, BLOCK_TYPE_CONTRACT_SEND, BLOCK_TYPE_USER_SEND,
};
use zenon_p2p::modern::backend::{parse_bootstrap_peer, ModernBackend, ModernBackendConfig};
use zenon_p2p::{Msg, MsgReadWriter, P2pError, Peer, Protocol, Server as _};
use zenon_protocol::{
    encode_hash_list, GetBlockHashesData, GetBlockHashesFromNumberData, StatusData, BLOCKS_MSG,
    BLOCK_HASHES_MSG, GET_BLOCKS_MSG, GET_BLOCK_HASHES_FROM_NUMBER_MSG, GET_BLOCK_HASHES_MSG,
    NEW_BLOCK_HASHES_MSG, NEW_BLOCK_MSG, PROTOCOL_VERSIONS, STATUS_MSG, TX_MSG,
};
use zenon_wallet::KeyPair;

use crate::cluster::{MixedCluster, CHAIN_ID};
use crate::compare::{now_ms, quiet_frontier};
use crate::rpc_client::{RpcClient, RpcMomentum};
use crate::shim::{join_all, Result};

const ALL_SIX: [usize; 6] = [0, 1, 2, 3, 4, 5];
/// `go1` and `rs1`.
const TARGETS: [usize; 2] = [0, 3];
/// How long a session listens after the attack.
const LISTEN: Duration = Duration::from_millis(2_500);
/// A node waits 5 s for the status of a peer.
const LISTEN_WITHOUT_STATUS: Duration = Duration::from_secs(8);
const SESSIONS_AT_ONCE: usize = 10;
/// What a node does first can depend on the moment: whether its question for the longer chain is out
/// before it has looked at the momentum, or whether its status still arrives when it ends the
/// session at once. An attack whose sessions went differently is run again, up to this often, until
/// each node has done what the other one did.
const TRIPS: usize = 6;

/// One session of the hostile peer.
#[derive(Clone, Default)]
struct Attack {
    name: String,
    /// The first message. `None`: the status of an honest peer.
    first: Option<(u64, Vec<u8>)>,
    /// Sends no first message at all.
    silent: bool,
    /// Blocks and height that the honest status claims, instead of those of the chain.
    head: Option<(Hash, u64)>,
    /// What comes after the status.
    send: Vec<(u64, Vec<u8>)>,
    /// The peer claims a higher chain. The node asks one such peer at a time, and what it does with
    /// a momentum depends on whether it syncs just now: no other session may run next to this one.
    alone: bool,
    /// What it answers when it is asked for hashes, and for blocks.
    hashes: Option<Vec<u8>>,
    blocks: Option<Vec<u8>>,
}

/// What a node did in a session.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
struct Course {
    /// The messages of the node, without the news of the live chain.
    said: Vec<String>,
    /// How the session stood in the end.
    end: &'static str,
}

/// Name of a message for the report.
fn code_name(code: u64) -> String {
    match code {
        STATUS_MSG => "Status".into(),
        NEW_BLOCK_HASHES_MSG => "NewBlockHashes".into(),
        TX_MSG => "Tx".into(),
        GET_BLOCK_HASHES_MSG => "GetBlockHashes".into(),
        BLOCK_HASHES_MSG => "BlockHashes".into(),
        GET_BLOCKS_MSG => "GetBlocks".into(),
        BLOCKS_MSG => "Blocks".into(),
        NEW_BLOCK_MSG => "NewBlock".into(),
        GET_BLOCK_HASHES_FROM_NUMBER_MSG => "GetBlockHashesFromNumber".into(),
        other => format!("code {other}"),
    }
}

fn shown(code: u64, payload: &[u8]) -> String {
    let mut text = format!("{} of {} bytes", code_name(code), payload.len());
    if payload.len() <= 80 {
        text += &format!(" {}", encode_hex(payload));
    } else {
        text += &format!(" sha3 {}", encode_hex(&sha3_256(payload)));
    }
    text
}

/// What a session needs to know of the chain.
#[derive(Clone)]
struct Chain {
    genesis: Hash,
    head: Hash,
    height: u64,
}

impl Chain {
    fn status(&self) -> StatusData {
        StatusData {
            protocol_version: PROTOCOL_VERSIONS[0],
            network_id: CHAIN_ID as u32,
            td: self.height,
            current_block: self.head,
            genesis_block: self.genesis,
        }
    }
}

/// The session itself, from the first message to the last.
async fn session(attack: &Attack, chain: &Chain, rw: &Arc<dyn MsgReadWriter>) -> Course {
    let mut course = Course::default();
    let first = match (&attack.first, attack.silent) {
        (_, true) => None,
        (Some(m), _) => Some(m.clone()),
        (None, _) => {
            let mut status = chain.status();
            if let Some((hash, height)) = attack.head {
                status.current_block = hash;
                status.td = height;
            }
            Some((STATUS_MSG, status.rlp_encode()))
        }
    };
    let wait = if attack.silent {
        LISTEN_WITHOUT_STATUS
    } else {
        LISTEN
    };
    let mut open = true;
    if let Some((code, payload)) = first {
        open &= rw.write_msg(Msg::from_bytes(code, payload)).await.is_ok();
    }
    // The node's own status comes first, whatever the peer has sent.
    match timeout(Duration::from_secs(5), rw.read_msg()).await {
        Ok(Ok(mut m)) if m.code == STATUS_MSG => {
            // Its head is that of the moment.
            let raw = m.payload.read_all();
            course.said.push(match StatusData::rlp_decode(&raw) {
                Ok(s) => format!(
                    "Status of {} bytes: version {}, network {}, genesis {}, a head {}",
                    raw.len(),
                    s.protocol_version,
                    s.network_id,
                    s.genesis_block,
                    if s.td >= chain.height {
                        "up to date"
                    } else {
                        "of long ago"
                    },
                ),
                Err(e) => format!("Status that cannot be read ({e:?}): {}", encode_hex(&raw)),
            });
        }
        Ok(Ok(mut m)) => {
            let raw = m.payload.read_all();
            course.said.push(shown(m.code, &raw));
        }
        Ok(Err(_)) => open = false,
        Err(_) => course.said.push("no status for 5 s".into()),
    }
    for (code, payload) in &attack.send {
        if open {
            open = rw
                .write_msg(Msg::from_bytes(*code, payload.clone()))
                .await
                .is_ok();
        }
    }
    let until = Instant::now() + wait;
    while open {
        let left = until.saturating_duration_since(Instant::now());
        match timeout(left, rw.read_msg()).await {
            Err(_) => break,
            Ok(Err(_)) => open = false,
            Ok(Ok(mut m)) => {
                let raw = m.payload.read_all();
                match m.code {
                    // News of the live chain.
                    NEW_BLOCK_HASHES_MSG | TX_MSG | NEW_BLOCK_MSG => continue,
                    _ => course.said.push(shown(m.code, &raw)),
                }
                let answer = match m.code {
                    GET_BLOCK_HASHES_MSG | GET_BLOCK_HASHES_FROM_NUMBER_MSG => {
                        attack.hashes.clone().map(|p| (BLOCK_HASHES_MSG, p))
                    }
                    GET_BLOCKS_MSG => attack.blocks.clone().map(|p| (BLOCKS_MSG, p)),
                    _ => None,
                };
                if let Some((code, payload)) = answer {
                    open = rw.write_msg(Msg::from_bytes(code, payload)).await.is_ok();
                }
            }
        }
    }
    course.end = if open { "open" } else { "ended by the node" };
    course
}

/// Connects to `target` with a new identity and runs `attack`. `None`: there was no session.
async fn run_attack(target: &str, attack: &Attack, chain: &Chain) -> Result<Option<Course>> {
    let done = Arc::new(Notify::new());
    let result: Arc<Mutex<Option<Course>>> = Arc::default();
    let protocol = Protocol {
        name: "eth".to_owned(),
        version: u64::from(PROTOCOL_VERSIONS[0]),
        // More than the protocol has, so that codes it does not know can be sent.
        length: 200,
        run: {
            let (done, result) = (Arc::clone(&done), Arc::clone(&result));
            let (attack, chain) = (attack.clone(), chain.clone());
            Arc::new(
                move |_: Arc<dyn Peer>,
                      rw: Arc<dyn MsgReadWriter>|
                      -> BoxFuture<'static, Result<(), P2pError>> {
                    let (done, result) = (Arc::clone(&done), Arc::clone(&result));
                    let (attack, chain) = (attack.clone(), chain.clone());
                    Box::pin(async move {
                        let course = session(&attack, &chain, &rw).await;
                        // A node that ended the session can be dialled again: the first counts.
                        result.lock().expect("no panic").get_or_insert(course);
                        done.notify_one();
                        Ok(())
                    })
                },
            )
        },
    };
    let key = loop {
        let mut seed = [0u8; 32];
        fill_random_bytes(&mut seed).map_err(|e| anyhow!("key of the hostile peer: {e}"))?;
        if let Ok(key) = SigningKey::from_slice(&seed) {
            break key;
        }
    };
    let server = ModernBackend::new(ModernBackendConfig {
        name: "hostile-peer".to_owned(),
        private_key: Some(key),
        listen_addr: "127.0.0.1:0".to_owned(),
        max_peers: 4,
        min_connected_peers: 1,
        bootstrap_peers: vec![
            parse_bootstrap_peer(target).map_err(|e| anyhow!("address of the target: {e}"))?
        ],
        dial_loop_interval: Duration::from_secs(60),
        protocols: vec![protocol],
        ..ModernBackendConfig::default()
    });
    server
        .start()
        .await
        .map_err(|e| anyhow!("start the hostile peer: {e}"))?;
    let _ = timeout(Duration::from_secs(20), done.notified()).await;
    server.stop().await;
    let course = result.lock().expect("no panic").take();
    Ok(course)
}

/// Sends `bytes` to the TCP port and returns everything that comes back, and how it ended.
async fn raw_bytes(port: u16, bytes: &[u8]) -> String {
    let Ok(mut tcp) = tokio::net::TcpStream::connect(("127.0.0.1", port)).await else {
        return "no connection".into();
    };
    let _ = tcp.write_all(bytes).await;
    let mut back = Vec::new();
    let mut buf = [0u8; 4096];
    let until = Instant::now() + Duration::from_secs(3);
    let end = loop {
        match timeout(
            until.saturating_duration_since(Instant::now()),
            tcp.read(&mut buf),
        )
        .await
        {
            Err(_) => break "open",
            // With unread bytes on the other side the end is a reset, otherwise not.
            Ok(Ok(0) | Err(_)) => break "ended by the node",
            Ok(Ok(n)) => back.extend_from_slice(&buf[..n]),
        }
    };
    format!("{} bytes {}, {end}", back.len(), encode_hex(&back))
}

/// The hash of every momentum up to `tip`.
async fn momentum_hashes(rpc: &RpcClient, tip: u64) -> Result<Vec<Hash>> {
    let mut all = Vec::with_capacity(tip as usize);
    while (all.len() as u64) < tip {
        let from = all.len() as u64 + 1;
        let page = rpc
            .momentums_by_height(from, (tip + 1 - from).min(500))
            .await?;
        if page.is_empty() {
            bail!("{} has no momentum at h={from}", rpc.name);
        }
        all.extend(page.iter().map(|m| Hash::from_hex_panic(&m.hash)));
    }
    Ok(all)
}

fn hash_list(hashes: &[Hash]) -> Vec<u8> {
    encode_hash_list(hashes)
}

fn hashes_back(hash: Hash, amount: u64) -> (u64, Vec<u8>) {
    (
        GET_BLOCK_HASHES_MSG,
        GetBlockHashesData { hash, amount }.rlp_encode(),
    )
}

fn hashes_from(number: u64, amount: u64) -> (u64, Vec<u8>) {
    (
        GET_BLOCK_HASHES_FROM_NUMBER_MSG,
        GetBlockHashesFromNumberData { number, amount }.rlp_encode(),
    )
}

/// All attacks, made for the chain as it stands: `h` its height, `at(k)` the hash at height `k`.
fn attacks(
    chain: &Chain,
    hashes: &[Hash],
    head: &RpcMomentum,
    pillar: &KeyPair,
    user: &KeyPair,
) -> Vec<Attack> {
    let h = chain.height;
    let at = |k: u64| hashes[k as usize - 1];
    let unknown = Hash::from_bytes_panic(&[0x5A; 32]);
    let mut all = Vec::new();
    let mut add = |name: &str, a: Attack| {
        all.push(Attack {
            name: name.to_owned(),
            ..a
        });
    };
    let send = |code: u64, payload: Vec<u8>| Attack {
        send: vec![(code, payload)],
        ..Attack::default()
    };
    let first = |code: u64, payload: Vec<u8>| Attack {
        first: Some((code, payload)),
        ..Attack::default()
    };

    // The status.
    let good = chain.status().rlp_encode();
    let status = |change: &dyn Fn(&mut StatusData)| {
        let mut s = chain.status();
        change(&mut s);
        first(STATUS_MSG, s.rlp_encode())
    };
    add("status: honest", Attack::default());
    add(
        "status: none",
        Attack {
            silent: true,
            ..Attack::default()
        },
    );
    add("status: version 60", status(&|s| s.protocol_version = 60));
    add("status: version 62", status(&|s| s.protocol_version = 62));
    add("status: network 1", status(&|s| s.network_id = 1));
    add(
        "status: another genesis",
        status(&|s| s.genesis_block = unknown),
    );
    add(
        "status: an unknown head of the same height",
        status(&|s| s.current_block = unknown),
    );
    add("status: height 0", status(&|s| s.td = 0));
    add("status: empty", first(STATUS_MSG, Vec::new()));
    add("status: an empty list", first(STATUS_MSG, vec![0xC0]));
    add(
        "status: cut off",
        first(STATUS_MSG, good[..good.len() - 1].to_vec()),
    );
    add(
        "status: a byte too many",
        first(STATUS_MSG, [&good[..], &[0]].concat()),
    );
    // The same five fields and a sixth: the length is one byte behind 0xF8.
    let mut six = good.clone();
    if six[0] == 0xF8 {
        six[1] += 1;
        six.push(0x01);
    }
    add("status: a sixth field", first(STATUS_MSG, six));
    add("status: another message first", first(TX_MSG, vec![0xC0]));
    add("status: twice", send(STATUS_MSG, good));

    // Questions of a peer that syncs.
    for (name, (code, payload)) in [
        ("hashes back: 1 of the head", hashes_back(at(h), 1)),
        ("hashes back: 3 of the head", hashes_back(at(h), 3)),
        ("hashes back: 0", hashes_back(at(h), 0)),
        (
            "hashes back: 513 from the middle",
            hashes_back(at(h / 2), 513),
        ),
        (
            "hashes back: 2^64-1 from the middle",
            hashes_back(at(h / 2), u64::MAX),
        ),
        ("hashes back: of genesis", hashes_back(at(1), 5)),
        ("hashes back: of an unknown one", hashes_back(unknown, 5)),
        ("hashes from: 1", hashes_from(1, 1)),
        ("hashes from: 0, one", hashes_from(0, 1)),
        ("hashes from: 0, five", hashes_from(0, 5)),
        ("hashes from: 7, sixteen", hashes_from(7, 16)),
        ("hashes from: none", hashes_from(7, 0)),
        ("hashes from: the head, ten", hashes_from(h, 10)),
        ("hashes from: the middle, all", hashes_from(h / 2, u64::MAX)),
        (
            "hashes from: far above the head",
            hashes_from(h + 1_000, 10),
        ),
        ("hashes from: 2^64-1", hashes_from(u64::MAX, u64::MAX)),
        ("blocks: genesis", (GET_BLOCKS_MSG, hash_list(&[at(1)]))),
        ("blocks: the head", (GET_BLOCKS_MSG, hash_list(&[at(h)]))),
        ("blocks: none", (GET_BLOCKS_MSG, hash_list(&[]))),
        (
            "blocks: an unknown one",
            (GET_BLOCKS_MSG, hash_list(&[unknown])),
        ),
        (
            "blocks: an unknown one between two",
            (GET_BLOCKS_MSG, hash_list(&[at(h), unknown, at(2)])),
        ),
        (
            "blocks: 256 times the same",
            (GET_BLOCKS_MSG, hash_list(&vec![at(h); 256])),
        ),
        (
            "blocks: 257 times the same",
            (GET_BLOCKS_MSG, hash_list(&vec![at(h); 257])),
        ),
        (
            "blocks: 1024 times the same",
            (GET_BLOCKS_MSG, hash_list(&vec![at(h); 1024])),
        ),
        (
            "blocks: as many as one may ask for",
            (GET_BLOCKS_MSG, hash_list(&hashes[..hashes.len().min(256)])),
        ),
    ] {
        add(name, send(code, payload));
    }

    // Every message with a payload that is none of its kind.
    for code in STATUS_MSG + 1..=GET_BLOCK_HASHES_FROM_NUMBER_MSG {
        let name = code_name(code);
        for (what, payload) in [
            ("nothing", Vec::new()),
            ("an empty list", vec![0xC0]),
            ("a string", vec![0x83, 1, 2, 3]),
            ("a list that is cut off", vec![0xF8, 0x05, 0x84, 0x08, 0xFF]),
            (
                "a list of short strings",
                vec![0xC4, 0x83, 0xFF, 0xFF, 0xFF],
            ),
            ("a list in a list", vec![0xC2, 0xC1, 0xC0]),
            ("a list and a byte", vec![0xC0, 0x00]),
        ] {
            add(&format!("{name}: {what}"), send(code, payload));
        }
    }
    for code in [9, 15, 16, 24, 100] {
        add(&format!("code {code}"), send(code, vec![0xC0]));
    }
    add(
        "Tx: 10 MiB of zeros",
        send(TX_MSG, vec![0; 10 * 1024 * 1024]),
    );

    // Momentums that are wrong.
    let ts = |secs: i64| Some(std::time::UNIX_EPOCH + Duration::from_secs(secs.max(0) as u64));
    let child = || Momentum {
        version: head.version,
        chain_identifier: CHAIN_ID,
        previous_hash: chain.head,
        height: h + 1,
        timestamp: ts(head.timestamp + 10),
        changes_hash: Hash::from_hex_panic(&head.changes_hash),
        public_key: pillar.public.to_vec(),
        next_fusion_price: head.next_fusion_price.unwrap_or(10_000),
        next_work_price: head.next_work_price.unwrap_or(10_000),
        ..Momentum::default()
    };
    let signed = |mut m: Momentum| {
        m.hash = m.compute_hash();
        m.signature = pillar.sign(m.hash.bytes()).to_vec();
        DetailedMomentum {
            momentum: m,
            account_blocks: Vec::new(),
        }
    };
    let mut wrong: Vec<(String, DetailedMomentum)> = Vec::new();
    for len in [0usize, 1, 31, 33, 64] {
        let mut m = child();
        m.public_key = vec![0xAA; len];
        wrong.push((format!("a public key of {len} bytes"), signed(m)));
    }
    for len in [0usize, 63, 65] {
        let mut d = signed(child());
        d.momentum.signature = vec![0xBB; len];
        wrong.push((format!("a signature of {len} bytes"), d));
    }
    let with = |change: &dyn Fn(&mut Momentum)| {
        let mut m = child();
        change(&mut m);
        signed(m)
    };
    wrong.push((
        "another changes hash".into(),
        with(&|m| m.changes_hash = Hash::from_bytes_panic(&[0xDE; 32])),
    ));
    wrong.push(("version 0".into(), with(&|m| m.version = 0)));
    wrong.push(("version 3".into(), with(&|m| m.version = 3)));
    wrong.push(("chain 1".into(), with(&|m| m.chain_identifier = 1)));
    wrong.push(("another height".into(), with(&|m| m.height = h + 5)));
    wrong.push((
        "an unknown parent".into(),
        with(&|m| m.previous_hash = Hash::from_bytes_panic(&[0x77; 32])),
    ));
    wrong.push((
        "the time of its parent".into(),
        with(&|m| m.timestamp = ts(head.timestamp)),
    ));
    wrong.push((
        "a time in an hour".into(),
        with(&|m| m.timestamp = ts(head.timestamp + 3_600)),
    ));
    wrong.push(("data".into(), with(&|m| m.data = vec![1, 2, 3])));
    let mut other_hash = signed(child());
    other_hash.momentum.hash = Hash::from_bytes_panic(&[0x66; 32]);
    wrong.push(("another hash".into(), other_hash));

    for (name, d) in &wrong {
        let Ok(news) = encode_detailed_momentum(d) else {
            continue;
        };
        add(
            &format!("NewBlock: {name}"),
            Attack {
                alone: true,
                ..send(NEW_BLOCK_MSG, news)
            },
        );
    }
    // The same offered as the head of a longer chain, and as an answer to the node's question.
    for (name, d) in wrong.iter().filter(|(n, _)| {
        [
            "a public key of 31 bytes",
            "another changes hash",
            "a signature of 63 bytes",
        ]
        .contains(&n.as_str())
    }) {
        let hash = d.momentum.hash;
        let blocks = encode_detailed_momentums(std::slice::from_ref(d)).ok();
        add(
            &format!("sync: {name}"),
            Attack {
                head: Some((hash, h + 1)),
                alone: true,
                hashes: Some(hash_list(&[hash, chain.head])),
                blocks: blocks.clone(),
                ..Attack::default()
            },
        );
        add(
            &format!("announced: {name}"),
            Attack {
                send: vec![(NEW_BLOCK_HASHES_MSG, hash_list(&[hash]))],
                alone: true,
                blocks,
                ..Attack::default()
            },
        );
    }
    add(
        "announced: an unknown one, no answer",
        send(NEW_BLOCK_HASHES_MSG, hash_list(&[unknown])),
    );
    add(
        "announced: an unknown one, an empty answer",
        Attack {
            send: vec![(NEW_BLOCK_HASHES_MSG, hash_list(&[unknown]))],
            blocks: Some(vec![0xC0]),
            ..Attack::default()
        },
    );
    add(
        "announced: 513 hashes",
        send(NEW_BLOCK_HASHES_MSG, hash_list(&vec![unknown; 513])),
    );
    add(
        "announced: known ones",
        send(NEW_BLOCK_HASHES_MSG, hash_list(&[at(h), at(2)])),
    );
    add(
        "Blocks: one that nobody asked for",
        send(
            BLOCKS_MSG,
            encode_detailed_momentums(&[signed(child())]).unwrap_or_default(),
        ),
    );
    add(
        "sync: no answer",
        Attack {
            head: Some((unknown, h + 50)),
            alone: true,
            ..Attack::default()
        },
    );
    // A side chain of three from two below the head.
    let mut side = Vec::new();
    let mut previous = at(h - 2);
    for step in 1..=3u64 {
        let d = with(&|m| {
            m.previous_hash = previous;
            m.height = h - 2 + step;
            m.timestamp = ts(head.timestamp - 15 + 10 * step as i64);
            m.changes_hash = Hash::from_bytes_panic(&[0xEE; 32]);
        });
        previous = d.momentum.hash;
        side.push(d);
    }
    let side_hashes: Vec<Hash> = side.iter().map(|d| d.momentum.hash).collect();
    add(
        "sync: a side chain of three",
        Attack {
            head: Some((previous, h + 1)),
            alone: true,
            hashes: Some(hash_list(
                &side_hashes
                    .iter()
                    .rev()
                    .copied()
                    .chain([at(h - 2), at(h - 3)])
                    .collect::<Vec<_>>(),
            )),
            blocks: encode_detailed_momentums(&side).ok(),
            ..Attack::default()
        },
    );

    // Account blocks that are wrong do not cost a peer its session.
    let block = |change: &dyn Fn(&mut AccountBlock)| {
        let mut b = AccountBlock {
            version: 1,
            chain_identifier: CHAIN_ID,
            block_type: BLOCK_TYPE_USER_SEND,
            address: pub_key_to_address(&user.public),
            to_address: PLASMA_CONTRACT,
            height: 1,
            public_key: user.public.to_vec(),
            ..AccountBlock::default()
        };
        change(&mut b);
        b.hash = b.compute_hash();
        b.signature = user.sign(b.hash.bytes()).to_vec();
        b
    };
    for (name, b) in [
        ("without plasma", block(&|_| ())),
        (
            "of a contract",
            block(&|b| b.block_type = BLOCK_TYPE_CONTRACT_SEND),
        ),
        ("of chain 1", block(&|b| b.chain_identifier = 1)),
        ("of type 9", block(&|b| b.block_type = 9)),
        (
            "with a key of 5 bytes",
            block(&|b| b.public_key = vec![1; 5]),
        ),
    ] {
        if let Ok(raw) = encode_account_blocks(&[b]) {
            add(&format!("Tx: a block {name}"), send(TX_MSG, raw));
        }
    }
    all
}

/// The chain at a moment at which `go1` and `rs1` agree and the next momentum is 3.5 s or more away.
async fn between_momentums(
    cluster: &MixedCluster,
    rpcs: &[RpcClient],
) -> Result<(Chain, Vec<Hash>, RpcMomentum)> {
    loop {
        let head = quiet_frontier(rpcs, Duration::from_secs(120)).await?;
        if !(1_000..=6_500).contains(&now_ms().rem_euclid(10_000)) {
            tokio::time::sleep(Duration::from_millis(100)).await;
            continue;
        }
        let hashes = momentum_hashes(&rpcs[0], head.height).await?;
        let chain = Chain {
            genesis: cluster.genesis_hash,
            head: Hash::from_hex_panic(&head.hash),
            height: head.height,
        };
        return Ok((chain, hashes, head));
    }
}

/// Phase 6: every attack against `go1` and `rs1` at the same time.
/// `only`: those with this text in their name.
pub async fn run_phase_6(cluster: &mut MixedCluster, only: &str) -> Result<()> {
    let phase = "Phase6-Hostile-Peer";
    println!("\n=== {phase} ===");
    let addresses: Vec<String> = TARGETS
        .iter()
        .map(|&i| cluster.nodes[i].multiaddr.clone())
        .collect();
    let rpcs = cluster.clients(&TARGETS);
    // Not the key of the next producer or of one that is on: one of a pillar that is there.
    let pillar = cluster.nodes[0].producer_account.keypair.clone();
    let user = cluster.users[9].keypair.clone();

    // What each node did, of the attacks that have not gone the same way yet.
    let mut different: BTreeMap<String, [Vec<Course>; 2]> = BTreeMap::new();
    let mut courses: Vec<(String, Course)> = Vec::new();
    // Names of the attacks that are left, in groups that run at once.
    let (chain, hashes, head) = between_momentums(cluster, &rpcs).await?;
    let (alone, together): (Vec<_>, Vec<_>) = attacks(&chain, &hashes, &head, &pillar, &user)
        .into_iter()
        .filter(|a| a.name.contains(only))
        .partition(|a| a.alone);
    let names = |some: &[Attack]| some.iter().map(|a| a.name.clone()).collect::<Vec<_>>();
    let mut groups: Vec<Vec<String>> = together.chunks(SESSIONS_AT_ONCE).map(names).collect();
    groups.extend(alone.chunks(1).map(names));
    for trip in 1..=TRIPS {
        for group in &groups {
            // Made anew for each group: a wrong child has to be one of the head of now.
            let (chain, hashes, head) = between_momentums(cluster, &rpcs).await?;
            let group: Vec<Attack> = attacks(&chain, &hashes, &head, &pillar, &user)
                .into_iter()
                .filter(|a| group.contains(&a.name))
                .collect();
            let both = join_all(
                group
                    .iter()
                    .flat_map(|a| addresses.iter().map(move |t| (a, t)))
                    .map(|(a, t)| run_attack(t, a, &chain))
                    .collect(),
            )
            .await
            .into_iter()
            .collect::<Result<Vec<_>>>()?;
            for (a, pair) in group.iter().zip(both.chunks(2)) {
                let none = Course {
                    said: Vec::new(),
                    end: "no session",
                };
                let seen = different.entry(a.name.clone()).or_default();
                for (of_node, now) in seen.iter_mut().zip(pair) {
                    of_node.push(now.clone().unwrap_or(none.clone()));
                }
                let same = seen[0]
                    .iter()
                    .find(|&c| *c != none && seen[1].contains(c))
                    .cloned();
                if let Some(course) = same {
                    different.remove(&a.name);
                    courses.push((a.name.clone(), course));
                }
            }
        }
        if different.is_empty() {
            break;
        }
        println!(
            "  Trip {trip}: {} attacks went differently: {}",
            different.len(),
            different.keys().cloned().collect::<Vec<_>>().join("; ")
        );
        // Alone, because the others can have been the reason.
        groups = different.keys().map(|n| vec![n.clone()]).collect();
    }
    for (name, [go, rs]) in &different {
        cluster.record_finding(
            "CRITICAL",
            phase,
            format!("go1 and rs1 treat a hostile peer differently: {name}"),
            format!("go1: {go:?}; rs1: {rs:?}"),
        );
    }
    let ended = courses
        .iter()
        .filter(|(_, c)| c.end == "ended by the node")
        .count();
    let answered = courses.iter().filter(|(_, c)| c.said.len() > 1).count();
    println!(
        "  [SAME] {} sessions of a hostile peer: {ended} ended by the node, {answered} with an answer or a question.",
        courses.len()
    );
    std::fs::write(
        cluster.work_dir.join("hostile_peer.json"),
        serde_json::to_string_pretty(
            &courses
                .iter()
                .map(|(n, c)| serde_json::json!({ "attack": n, "said": c.said, "end": c.end }))
                .collect::<Vec<_>>(),
        )?,
    )?;
    if only.is_empty() && (ended < 20 || answered < 20) {
        cluster.record_finding(
            "HIGH",
            phase,
            "The hostile peer hardly reached the nodes",
            format!(
                "{ended} sessions ended, {answered} answered of {}",
                courses.len()
            ),
        );
    }

    // Bytes that are no libp2p at all, and a start that is.
    let hello = b"\x13/multistream/1.0.0\n";
    let probes: [(&str, Vec<u8>); 7] = [
        ("2 KiB of 0xFF", vec![0xFF; 2048]),
        ("2 KiB of zeros", vec![0; 2048]),
        (
            "a request of a browser",
            b"GET / HTTP/1.1\r\nHost: x\r\n\r\n".to_vec(),
        ),
        ("only a greeting", hello.to_vec()),
        ("an unknown protocol", [&hello[..], b"\x05/foo\n"].concat()),
        ("two greetings", [&hello[..], &hello[..]].concat()),
        ("a line without an end", vec![0x0A, b'/', b'a']),
    ];
    for (name, bytes) in &probes {
        let answers = join_all(
            TARGETS
                .iter()
                .map(|&i| raw_bytes(cluster.nodes[i].p2p_port, bytes))
                .collect(),
        )
        .await;
        if answers[0] != answers[1] {
            cluster.record_finding(
                "CRITICAL",
                phase,
                format!("go1 and rs1 answer raw bytes differently: {name}"),
                format!("go1: {}; rs1: {}", answers[0], answers[1]),
            );
        }
    }
    println!(
        "  [SAME] {} kinds of raw bytes on the P2P port.",
        probes.len()
    );

    let height = cluster.go1().frontier_momentum().await?.height;
    cluster
        .wait_all_height(&ALL_SIX, height + 2, Duration::from_secs(120))
        .await?;
    cluster.check_all(phase).await?;
    Ok(())
}
