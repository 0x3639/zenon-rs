//! Phase 6: a hostile peer. It opens a session of its own for every attack, once with `go1` and at
//! the same time with `rs1`, over `/znn/eth/1`. What a node sends in a session, whether it ends the
//! session, and why it refuses what it was given has to be what go-zenon-v1 does ([`judge`]), and
//! what the two nodes send has to be the same to the byte. Then the same for raw bytes on the TCP
//! port of the P2P server.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use k256::ecdsa::SigningKey;
use serde_json::json;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::sync::Notify;
use tokio::time::{sleep, timeout, Instant};
use zenon_abi::definition::PlasmaVariables;
use zenon_common::crypto::fill_random_bytes;
use zenon_common::encoding::hex::encode_hex;
use zenon_common::math::I512;
use zenon_common::types::{Address, Hash};
use zenon_node::BoxFuture;
use zenon_nom::{
    decode_account_blocks, decode_detailed_momentum, AccountBlock, Momentum, BLOCK_TYPE_USER_SEND,
    DYNAMIC_PLASMA_MOMENTUM_VERSION,
};
use zenon_p2p::modern::backend::{parse_bootstrap_peer, ModernBackend, ModernBackendConfig};
use zenon_p2p::{Msg, MsgReadWriter, P2pError, Peer, Protocol, Server as _};
use zenon_protocol::{decode_hash_list, NEW_BLOCK_HASHES_MSG, NEW_BLOCK_MSG, STATUS_MSG, TX_MSG};

use crate::attacks::{
    attacks, judge, last_question, same_bytes, Attack, Chain, Course, End, First, Material,
    Message, News, Race, VERSION, WITH_BLOCK,
};
use crate::cluster::{enode_pubkey_hex, MixedCluster};
use crate::compare::{now_ms, quiet_frontier};
use crate::nets::copy_chain;
use crate::rpc_client::{znn, RpcClient, RpcMomentum};
use crate::shim::{join_all, Context, Result};
use crate::slots::elected_at;

const ALL_SIX: [usize; 6] = [0, 1, 2, 3, 4, 5];
/// `go1` and `rs1`.
pub const TARGETS: [usize; 2] = [0, 3];
/// How long a session listens after the attack. A node that has asked for something waits longer
/// before it asks again, or another peer.
const LISTEN: Duration = Duration::from_millis(2_500);
/// How much longer if the node has not yet said all that it has to: it may be slow.
const LISTEN_LONGER: Duration = Duration::from_secs(2);
/// A node waits 5 s for the status of a peer.
const LISTEN_WITHOUT_STATUS: Duration = Duration::from_secs(8);
/// How long the node may take for its answer to the last question.
const LAST_ANSWER: Duration = Duration::from_secs(3);
/// The account whose blocks the hostile peer sends.
const USER: usize = 9;
const SESSIONS_AT_ONCE: usize = 10;
/// The attacks are made for the head of the chain. If a new one comes while they run, they are made
/// and run again, whatever the nodes did, up to this often in a row.
const HEADS: usize = 6;

/// What the sessions of a moment have in common.
struct Moment {
    chain: Chain,
    status: Vec<u8>,
}

/// Notes what a node tells its peers by itself. False: it is something else.
fn news(code: u64, raw: &[u8], found: &mut BTreeSet<News>) -> bool {
    let news: Vec<News> = match code {
        NEW_BLOCK_HASHES_MSG => match decode_hash_list(raw, 512) {
            Ok(hashes) => hashes.into_iter().map(News::Momentum).collect(),
            Err(_) => return false,
        },
        NEW_BLOCK_MSG => match decode_detailed_momentum(raw) {
            Ok(d) => vec![News::Momentum(d.momentum.hash)],
            Err(_) => return false,
        },
        TX_MSG => match decode_account_blocks(raw) {
            Ok(blocks) => blocks.iter().map(|b| News::Block(b.hash)).collect(),
            Err(_) => return false,
        },
        _ => return false,
    };
    found.extend(news);
    true
}

/// The session itself, from the first message to the last. `peer`: see [`Course::peer`].
async fn session(
    peer: String,
    attack: &Attack,
    moment: &Moment,
    rw: &Arc<dyn MsgReadWriter>,
) -> Course {
    let mut course = Course::new(peer, End::Ended);
    let write = |(code, payload): Message| async move {
        rw.write_msg(Msg::from_bytes(code, payload)).await.is_ok()
    };
    let first = match &attack.first {
        First::Honest => Some((STATUS_MSG, moment.status.clone())),
        First::Claims(hash, height) => {
            let mut status = moment.chain.status();
            status.current_block = *hash;
            status.td = *height;
            Some((STATUS_MSG, status.rlp_encode()))
        }
        First::Raw(code, payload) => Some((*code, payload.clone())),
        First::Nothing => None,
    };
    let wait = match first {
        Some(_) => LISTEN,
        None => LISTEN_WITHOUT_STATUS,
    };
    // A node that ends the session while the peer still writes has ended it all the same.
    if let Some(first) = first {
        if !write(first).await {
            return course;
        }
    }
    // The node's own status comes first, whatever the peer has sent.
    match timeout(Duration::from_secs(5), rw.read_msg()).await {
        Ok(Ok(mut m)) => {
            let raw = m.payload.read_all();
            if m.code == STATUS_MSG {
                course.status = Some(raw);
            } else {
                course.said.push((m.code, raw));
            }
        }
        Ok(Err(_)) => return course,
        Err(_) => {}
    }
    for message in &attack.send {
        if !write(message.clone()).await {
            return course;
        }
    }
    let until = Instant::now() + wait;
    loop {
        let more = match course.said.len() < attack.wanted.said.len() {
            true => LISTEN_LONGER,
            false => Duration::ZERO,
        };
        let left = (until + more).saturating_duration_since(Instant::now());
        match timeout(left, rw.read_msg()).await {
            Err(_) => break,
            Ok(Err(_)) => return course,
            Ok(Ok(mut m)) => {
                let raw = m.payload.read_all();
                if news(m.code, &raw, &mut course.news) {
                    continue;
                }
                let answer = attack.offers.answer(m.code, &raw);
                course.said.push((m.code, raw));
                if let Some(answer) = answer {
                    if !write(answer).await {
                        return course;
                    }
                }
            }
        }
    }
    // The node handles one message after the other, so its answer shows that it has handled all
    // others and still takes the peer for one.
    let [question, answer] = last_question(&moment.chain);
    if !write(question).await {
        return course;
    }
    let until = Instant::now() + LAST_ANSWER;
    course.end = loop {
        let left = until.saturating_duration_since(Instant::now());
        match timeout(left, rw.read_msg()).await {
            Err(_) => break End::Silent,
            Ok(Err(_)) => break End::Ended,
            Ok(Ok(mut m)) => {
                let raw = m.payload.read_all();
                if (m.code, &raw) == (answer.0, &answer.1) {
                    break End::Open;
                }
                if !news(m.code, &raw, &mut course.news) {
                    course.said.push((m.code, raw));
                }
            }
        }
    };
    course
}

/// Connects to `target` with a new identity and runs `attack`, but for [`Attack::before`].
async fn one_session(target: &str, attack: &Attack, moment: &Arc<Moment>) -> Result<Course> {
    let key = loop {
        let mut seed = [0u8; 32];
        fill_random_bytes(&mut seed).map_err(|e| anyhow!("key of the hostile peer: {e}"))?;
        if let Ok(key) = SigningKey::from_slice(&seed) {
            break key;
        }
    };
    let id = enode_pubkey_hex(&key)[..16].to_owned();
    let done = Arc::new(Notify::new());
    let result: Arc<Mutex<Option<Course>>> = Arc::default();
    let protocol = Protocol {
        name: "eth".to_owned(),
        version: u64::from(VERSION),
        // More than the protocol has, so that codes it does not know can be sent.
        length: 200,
        run: {
            let (done, result) = (Arc::clone(&done), Arc::clone(&result));
            let (attack, moment) = (Arc::new(attack.clone()), Arc::clone(moment));
            let id = id.clone();
            Arc::new(
                move |_: Arc<dyn Peer>,
                      rw: Arc<dyn MsgReadWriter>|
                      -> BoxFuture<'static, Result<(), P2pError>> {
                    let (done, result) = (Arc::clone(&done), Arc::clone(&result));
                    let (attack, moment) = (Arc::clone(&attack), Arc::clone(&moment));
                    let id = id.clone();
                    Box::pin(async move {
                        let course = session(id, &attack, &moment, &rw).await;
                        // A node that ended the session can be dialled again: the first counts.
                        result.lock().expect("no panic").get_or_insert(course);
                        done.notify_one();
                        Ok(())
                    })
                },
            )
        },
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
    let finished = timeout(Duration::from_secs(20), done.notified()).await;
    server.stop().await;
    let course = result.lock().expect("no panic").take();
    let course = course.filter(|_| finished.is_ok());
    Ok(course.unwrap_or_else(|| Course::new(id, End::NoSession)))
}

/// Runs `attack` against `target`, after what another peer has to do before.
async fn run_attack(target: &str, attack: &Attack, moment: &Arc<Moment>) -> Result<Course> {
    let before = match &attack.before {
        Some(before) => Some(Box::new(one_session(target, before, moment).await?)),
        None => None,
    };
    Ok(Course {
        before,
        ..one_session(target, attack, moment).await?
    })
}

/// Sends `bytes` to the TCP port and returns everything that comes back, and how it ended.
async fn raw_bytes(port: u16, bytes: &[u8]) -> Result<String> {
    let mut tcp = tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .with_context(|| format!("connect to the P2P port {port}"))?;
    // The node may end the connection before it has got everything. The reading below shows that.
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
    Ok(format!("{} bytes {}, {end}", back.len(), encode_hex(&back)))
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

/// What the next momentum has to know of this one.
fn header(m: &RpcMomentum) -> Result<Momentum> {
    let price = |p: Option<u64>| match p {
        None if m.version >= DYNAMIC_PLASMA_MOMENTUM_VERSION => {
            Err(anyhow!("h={} has no price", m.height))
        }
        p => Ok(p.unwrap_or(0)),
    };
    Ok(Momentum {
        version: m.version,
        hash: Hash::from_hex_panic(&m.hash),
        height: m.height,
        timestamp_unix: m.timestamp as u64,
        next_fusion_price: price(m.next_fusion_price)?,
        next_work_price: price(m.next_work_price)?,
        ..Momentum::default()
    })
}

/// `embedded.plasma.getVariables`.
async fn plasma_variables(rpc: &RpcClient) -> Result<PlasmaVariables> {
    let method = "embedded.plasma.getVariables";
    let answer: serde_json::Value = rpc.call(method, json!([])).await?;
    let number = |key: &str| {
        let value = answer.get(key).and_then(serde_json::Value::as_u64);
        value.ok_or_else(|| anyhow!("{method} without {key}: {answer}"))
    };
    Ok(PlasmaVariables {
        max_base_plasma_in_momentum: number("MaxBasePlasmaInMomentum")?,
        fused_plasma_target: number("FusedPlasmaTarget")?,
        pow_plasma_target: number("PowPlasmaTarget")?,
        max_price_change_percent: u8::try_from(number("MaxPriceChangePercent")?)?,
        price_change_denominator: u8::try_from(number("PriceChangeDenominator")?)?,
    })
}

/// The validators that have the two slots after that of `head`. `None`: one is of none of the six, or
/// `rs1` has another head by now. An error: `rs1` wrote to its files while they were copied.
fn next_elected(cluster: &MixedCluster, head: &RpcMomentum) -> Result<Option<[usize; 2]>> {
    let copy = cluster.work_dir.join("elections");
    if copy.exists() {
        std::fs::remove_dir_all(&copy)?;
    }
    copy_chain(&cluster.nodes[TARGETS[1]].data_dir, &copy)?;
    let slots = [10, 20].map(|after| head.timestamp + after);
    let (at, elected) = elected_at(&copy, &cluster.genesis_path, slots)?;
    std::fs::remove_dir_all(&copy)?;
    let of = |address| {
        cluster
            .nodes
            .iter()
            .position(|n| n.producer_addr == address)
    };
    Ok(match elected.map(of) {
        [Some(next), Some(later)] if at.to_string() == head.hash => Some([next, later]),
        _ => None,
    })
}

/// A validator that has neither of these two's slots.
fn neither(a: usize, b: usize) -> usize {
    ALL_SIX
        .into_iter()
        .find(|i| ![a, b].contains(i))
        .expect("six validators")
}

/// A block of an account that is not used otherwise in phase 6, which waits for its momentum in both
/// nodes. It has what a pillar adds to a block when it executes it.
///
/// `None`: one of an earlier attack still waits, and only the first one of an account can be the next
/// in a momentum. Or `head` is no longer the frontier, so a momentum may have the block already.
async fn waiting_block(
    cluster: &MixedCluster,
    rpcs: &[RpcClient],
    head: &RpcMomentum,
) -> Result<Option<AccountBlock>> {
    let user = &cluster.users[USER + 1];
    for rpc in rpcs {
        if !rpc.unconfirmed_blocks(user.address).await?.is_empty() {
            return Ok(None);
        }
    }
    let mut block = user
        .build_block(
            &rpcs[0],
            BLOCK_TYPE_USER_SEND,
            cluster.funder.address,
            znn(),
            I512::from(1u64),
            Vec::new(),
            Hash::ZERO,
            None,
        )
        .await?;
    if let Err(e) = rpcs[0].publish_block(&block).await? {
        bail!("{} refuses the block for an attack: {e}", rpcs[0].name);
    }
    let text = block.hash.to_string();
    let until = Instant::now() + Duration::from_secs(3);
    for rpc in rpcs {
        let found = loop {
            let waiting = rpc.unconfirmed_blocks(user.address).await?;
            if let Some(b) = waiting.into_iter().find(|b| b["hash"] == text.as_str()) {
                break b;
            }
            if rpc.frontier_momentum().await?.hash != head.hash {
                return Ok(None);
            }
            if Instant::now() > until {
                bail!("{} does not get the block {text}", rpc.name);
            }
            sleep(Duration::from_millis(50)).await;
        };
        let number = |key: &str| {
            let value = found[key].as_u64();
            value.ok_or_else(|| anyhow!("a block without {key}: {found}"))
        };
        block.base_plasma = number("basePlasma")?;
        block.total_plasma = number("usedPlasma")?;
        block.changes_hash = found["changesHash"]
            .as_str()
            .map(Hash::from_hex_panic)
            .ok_or_else(|| anyhow!("a block without changesHash: {found}"))?;
    }
    Ok(Some(block))
}

/// What the attacks are made of, at a moment at which `go1` and `rs1` agree and the next momentum is
/// 4 s or more away.
///
/// `with_block`: whether [`Material::waiting`] is needed. Else it is a block that nobody has.
async fn between_momentums(
    cluster: &MixedCluster,
    rpcs: &[RpcClient],
    with_block: bool,
) -> Result<Material> {
    let until = Instant::now() + Duration::from_secs(180);
    let mut no_copy = None;
    loop {
        if Instant::now() > until {
            bail!("no moment within 180 s at which a hostile peer can attack: {no_copy:?}");
        }
        let head = quiet_frontier(rpcs, Duration::from_secs(120)).await?;
        // The head has to be of this slot: whether a momentum is early goes by the clock.
        if !(1_000..=6_000).contains(&(now_ms() - head.timestamp * 1000)) {
            sleep(Duration::from_millis(100)).await;
            continue;
        }
        let [elected, elected_later] = match next_elected(cluster, &head) {
            Ok(Some(elected)) => elected,
            // A slot is of the pillar that nobody runs, or `rs1` wrote while it was copied.
            other => {
                no_copy = other.err();
                sleep(Duration::from_millis(500)).await;
                continue;
            }
        };
        let hashes = momentum_hashes(&rpcs[0], head.height).await?;
        let last = rpcs[0].momentums_by_height(head.height - 2, 3).await?;
        let last: Vec<Momentum> = last.iter().map(header).collect::<Result<_>>()?;
        let last: [Momentum; 3] = last
            .try_into()
            .map_err(|_| anyhow!("the chain has fewer than three momentums"))?;
        let producer = cluster
            .nodes
            .iter()
            .find(|n| n.producer_addr.to_string() == head.producer)
            .ok_or_else(|| anyhow!("h={} is of no validator: {}", head.height, head.producer))?;
        let user = &cluster.users[USER];
        let good_block = user
            .build_block(
                &rpcs[0],
                BLOCK_TYPE_USER_SEND,
                cluster.funder.address,
                znn(),
                I512::from(1u64),
                Vec::new(),
                Hash::ZERO,
                None,
            )
            .await?;
        let waiting = match with_block {
            true => waiting_block(cluster, rpcs, &head).await?,
            false => Some(good_block.clone()),
        };
        let Some(waiting) = waiting else {
            sleep(Duration::from_millis(500)).await;
            continue;
        };
        if hashes[0] != cluster.genesis_hash {
            bail!("another genesis than that of the net");
        }
        return Ok(Material {
            chain: Chain { hashes },
            last,
            variables: plasma_variables(&rpcs[0]).await?,
            producer_of_head: producer.producer_account.keypair.clone(),
            elected: cluster.nodes[elected].producer_account.keypair.clone(),
            elected_later: cluster.nodes[elected_later]
                .producer_account
                .keypair
                .clone(),
            not_elected: cluster.nodes[neither(elected, elected_later)]
                .producer_account
                .keypair
                .clone(),
            waiting,
            user: user.keypair.clone(),
            good_block,
        });
    }
}

/// Whether both nodes still have the head for which the attacks were made.
async fn same_head(rpcs: &[RpcClient], chain: &Chain) -> Result<bool> {
    for rpc in rpcs {
        if rpc.frontier_momentum().await?.hash != chain.head().to_string() {
            return Ok(false);
        }
    }
    Ok(true)
}

/// One attack and what each node did, by the index in [`TARGETS`].
struct Outcome {
    attack: Attack,
    status: Vec<u8>,
    courses: BTreeMap<usize, Course>,
}

/// Runs the attacks with these names at the same time, at one head of the chain. Adds to `heads` how
/// often a new momentum came in between.
async fn run_group(
    cluster: &MixedCluster,
    rpcs: &[RpcClient],
    names: &[String],
    heads: &mut usize,
) -> Result<Vec<Outcome>> {
    for _ in 0..HEADS {
        let with_block = names.iter().any(|n| n.contains(WITH_BLOCK));
        let material = between_momentums(cluster, rpcs, with_block).await?;
        let group: Vec<Attack> = attacks(&material)?
            .into_iter()
            .filter(|a| names.contains(&a.name))
            .collect();
        let status = material.chain.status().rlp_encode();
        let moment = Arc::new(Moment {
            chain: material.chain,
            status,
        });
        let nodes = TARGETS.map(|i| &cluster.nodes[i]);
        let logged = nodes.map(|n| std::fs::metadata(&n.log_path).map(|m| m.len()));
        let runs: Vec<(usize, usize)> = group
            .iter()
            .enumerate()
            .flat_map(|(i, a)| (0..TARGETS.len()).map(move |t| (i, t, a.target)))
            .filter(|(_, t, only)| only.is_none_or(|o| o == *t))
            .map(|(i, t, _)| (i, t))
            .collect();
        let courses = join_all(
            runs.iter()
                .map(|&(i, t)| run_attack(&nodes[t].multiaddr, &group[i], &moment))
                .collect(),
        )
        .await
        .into_iter()
        .collect::<Result<Vec<_>>>()?;
        // Without a status nothing but the status of the node depends on the chain, and that comes
        // at once. The node waits so long that there is always a new momentum.
        let any_head = group.iter().all(|a| matches!(a.first, First::Nothing));
        if !any_head && !same_head(rpcs, &moment.chain).await? {
            *heads += 1;
            continue;
        }
        let mut outcomes: Vec<Outcome> = group
            .into_iter()
            .map(|attack| Outcome {
                attack,
                status: moment.status.clone(),
                courses: BTreeMap::new(),
            })
            .collect();
        // A line can come a moment after the end of the session.
        let until = Instant::now() + Duration::from_secs(3);
        loop {
            let mut all_there = true;
            for (&(i, t), course) in runs.iter().zip(&courses) {
                let from = *logged[t]
                    .as_ref()
                    .map_err(|e| anyhow!("log of {}: {e}", nodes[t].name))?;
                let log = std::fs::read(&nodes[t].log_path)?;
                let new = String::from_utf8_lossy(&log[from as usize..]);
                let mut course = course.clone();
                all_there &= course.read_log(&outcomes[i].attack, &new);
                outcomes[i].courses.insert(t, course);
            }
            if all_there || Instant::now() > until {
                return Ok(outcomes);
            }
            sleep(Duration::from_millis(100)).await;
        }
    }
    bail!("a new momentum came {HEADS} times while the hostile peer attacked: {names:?}")
}

/// Whether the node has the block of `address`, on the chain or waiting for a momentum.
async fn has_block(rpc: &RpcClient, address: Address, hash: Hash) -> Result<bool> {
    // In this order: one that a momentum takes in between is found all the same.
    let text = hash.to_string();
    let waiting = rpc.unconfirmed_blocks(address).await?;
    Ok(waiting.iter().any(|b| b["hash"] == text.as_str())
        || rpc.block_by_hash(hash).await?.is_some())
}

/// The account blocks of an attack which a node does not have as it should. They are of `address`.
async fn wrong_blocks(
    rpcs: &[RpcClient],
    address: Address,
    attack: &Attack,
) -> Result<Vec<String>> {
    let mut wrong = Vec::new();
    for &(hash, wanted) in &attack.wanted.blocks {
        for rpc in rpcs {
            // One that the other node was given comes on its own way.
            let until = Instant::now() + Duration::from_secs(5);
            let mut has = has_block(rpc, address, hash).await?;
            while !has && wanted && Instant::now() < until {
                sleep(Duration::from_millis(100)).await;
                has = has_block(rpc, address, hash).await?;
            }
            if has != wanted {
                let has = if has { "has" } else { "does not have" };
                wrong.push(format!("{} {has} the block {hash}", rpc.name));
            }
        }
    }
    Ok(wrong)
}

/// Phase 6: every attack against `go1` and `rs1` at the same time.
/// `only`: those with this text in their name.
pub async fn run_phase_6(cluster: &mut MixedCluster, only: &str) -> Result<()> {
    let phase = "Phase6-Hostile-Peer";
    println!("\n=== {phase} ===");
    let rpcs = cluster.clients(&TARGETS);
    let user = cluster.users[USER].address;

    // Groups of names: the attacks are made anew for each group.
    let (single, together): (Vec<_>, Vec<_>) =
        attacks(&between_momentums(cluster, &rpcs, false).await?)?
            .into_iter()
            .filter(|a| a.name.contains(only))
            .partition(|a| a.alone || matches!(a.first, First::Nothing));
    let names = |some: &[Attack]| some.iter().map(|a| a.name.clone()).collect::<Vec<_>>();
    let mut groups: Vec<Vec<String>> = together.chunks(SESSIONS_AT_ONCE).map(names).collect();
    groups.extend(single.chunks(1).map(names));
    if groups.is_empty() {
        bail!("no attack has {only:?} in its name");
    }

    let mut report = Vec::new();
    let mut told: [BTreeSet<News>; 2] = Default::default();
    let (mut heads, mut raced, mut differ, mut ended) = (0, 0, 0, 0);
    for group in &groups {
        let mut leaves_a_sync = false;
        for outcome in run_group(cluster, &rpcs, group, &mut heads).await? {
            let Outcome {
                attack,
                status,
                courses,
            } = outcome;
            leaves_a_sync |= attack.leaves_a_sync;
            let mut wrong = wrong_blocks(&rpcs, user, &attack).await?;
            for (&t, course) in &courses {
                for course in [Some(course), course.before.as_deref()] {
                    told[t].extend(course.iter().flat_map(|c| &c.news));
                }
                let kind = cluster.nodes[TARGETS[t]].kind;
                let judged = judge(&attack, &status, kind, course);
                wrong.extend(judged.iter().map(|w| format!("{}: {w}", rpcs[t].name)));
                raced += usize::from(match &attack.wanted.race {
                    Some(Race::Question(q)) => course.said.contains(q),
                    Some(Race::Status) => course.status.is_none(),
                    None => false,
                });
            }
            let shown_courses: Vec<String> = courses
                .iter()
                .map(|(&t, c)| format!("{}: {}", rpcs[t].name, c.shown()))
                .collect();
            let all: Vec<&Course> = courses.values().collect();
            let same = all.windows(2).all(|w| {
                same_bytes(&attack, w[0], w[1])
                    && (w[0].verdicts == w[1].verdicts || attack.wanted.both_faults)
            });
            if !same {
                wrong.push("the two nodes did not do the same".into());
            }
            if !wrong.is_empty() {
                differ += 1;
                cluster.record_finding(
                    "CRITICAL",
                    phase,
                    format!(
                        "Not what go-zenon-v1 does with a hostile peer: {}",
                        attack.name
                    ),
                    format!("{}. {}", wrong.join("; "), shown_courses.join("; ")),
                );
            }
            ended += usize::from(attack.wanted.ends);
            report.push(json!({
                "attack": attack.name,
                "wrong": wrong,
                "courses": shown_courses,
            }));
        }
        if leaves_a_sync {
            let height = rpcs[0].frontier_momentum().await?.height;
            cluster
                .wait_all_height(&TARGETS, height + 1, Duration::from_secs(120))
                .await?;
        }
    }
    std::fs::write(
        cluster.work_dir.join("hostile_peer.json"),
        serde_json::to_string_pretty(&report)?,
    )?;
    let total = report.len();
    println!(
        "  [{}] {total} attacks of a hostile peer, {differ} not as go-zenon-v1 does it. {ended} of them have to end the session. \
         The moment decided {raced} times whether a question or the status came. New momentums came in between {heads} times.",
        if differ == 0 { "SAME" } else { "DIFFERENT" }
    );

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
    let mut differ = 0;
    for (name, bytes) in &probes {
        let answers = join_all(
            TARGETS
                .iter()
                .map(|&i| raw_bytes(cluster.nodes[i].p2p_port, bytes))
                .collect(),
        )
        .await
        .into_iter()
        .collect::<Result<Vec<_>>>()?;
        if answers[0] != answers[1] {
            differ += 1;
            cluster.record_finding(
                "CRITICAL",
                phase,
                format!("go1 and rs1 answer raw bytes differently: {name}"),
                format!("go1: {}; rs1: {}", answers[0], answers[1]),
            );
        }
    }
    println!(
        "  [{}] {} kinds of raw bytes on the P2P port.",
        if differ == 0 { "SAME" } else { "DIFFERENT" },
        probes.len()
    );

    let height = cluster.go1().frontier_momentum().await?.height;
    let height = cluster
        .wait_all_height(&ALL_SIX, height + 2, Duration::from_secs(120))
        .await?;
    check_news(cluster, phase, &told, height).await?;
    cluster.check_all(phase).await?;
    Ok(())
}

/// Everything that the nodes told the hostile peer by themselves is on the chain. So neither has
/// passed on anything that another session had sent it.
async fn check_news(
    cluster: &mut MixedCluster,
    phase: &str,
    told: &[BTreeSet<News>; 2],
    height: u64,
) -> Result<()> {
    let go1 = cluster.go1();
    let chain: BTreeSet<Hash> = momentum_hashes(&go1, height).await?.into_iter().collect();
    for (t, news) in told.iter().enumerate() {
        let mut wrong = Vec::new();
        for n in news {
            let there = match n {
                News::Momentum(h) => chain.contains(h),
                News::Block(h) => go1.block_by_hash(*h).await?.is_some(),
            };
            if !there {
                wrong.push(format!("{n:?}"));
            }
        }
        let name = cluster.nodes[TARGETS[t]].name.clone();
        println!(
            "  {name} told the hostile peer of {} momentums and account blocks by itself.",
            news.len()
        );
        if !wrong.is_empty() {
            cluster.record_finding(
                "CRITICAL",
                phase,
                format!("{name} tells its peers of what is not on the chain"),
                wrong.join(", "),
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_node_that_nobody_can_reach_has_not_answered_raw_bytes() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        // Nobody listens on the port of a client, and nobody else can take it.
        let client = std::net::TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let port = client.local_addr().unwrap().port();
        let e = raw_bytes(port, b"GET / HTTP/1.1\r\n\r\n").await;
        let e = e.expect_err("nobody listens there").to_string();
        let wanted = format!("connect to the P2P port {port}: ");
        assert!(e.starts_with(&wanted), "{e}");
    }
}
