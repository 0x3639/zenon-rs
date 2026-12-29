//! Phase 9: the same chain three times.
//!
//! The six validators stop, and three nets of six nodes continue their chain with the same six
//! producer keys: one net of Go nodes, one of Rust nodes and a mixed one. The nets know nothing of
//! each other and get the same user blocks at the same time. What a pillar does then depends on
//! its program only: who produces when, which contract receives it makes, when it calls `Update()`
//! and what the contracts pay, the prices, the order of the blocks in a momentum. So all three
//! chains have to be the same to the last byte.
//!
//! The nets start below height 300, where the contracts are updated for the first time, and after
//! epoch 0 has ended, so the updates pay the rewards of a real epoch.

use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tokio::time::sleep;
use zenon_abi::definition::{ABI_COMMON, UPDATE_METHOD_NAME};
use zenon_common::encoding::base64::encode_base64_std;
use zenon_common::types::PILLAR_CONTRACT;

use crate::cluster::{MixedCluster, NodeImpl};
use crate::compare::{first_difference, now_ms, quiet_frontier, same_frontier, slot_of};
use crate::nets::{copy_chain, rollback_line, stop_nodes, SideNode};
use crate::rpc_client::RpcClient;
use crate::shim::{join_all, Result, StdRng};
use crate::traffic;

const PHASE: &str = "Phase9-SameChainThrice";
/// `UpdateMinMomentumHeightDiff` of go-zenon-v1: from this height on a producer updates the
/// contracts that were never updated.
const FIRST_UPDATE: u64 = 300;
/// Seconds of a tick, for which the producers are elected together.
const TICK_SEC: i64 = 300;
/// Slots in which [`behind_the_chain`] compares the producers.
const LATE_SLOTS: i64 = 6;
/// Momentums that the nets make before and after [`FIRST_UPDATE`].
const BEFORE: u64 = 8;
const AFTER: u64 = 14;
/// Tries to get three nets that did not miss different slots. Eighteen nodes start on one machine,
/// so a node can be too late for its slot; a net that made another block in the same slot is a
/// difference at once.
const ATTEMPTS: usize = 3;

const G: NodeImpl = NodeImpl::Go;
const R: NodeImpl = NodeImpl::Rust;
/// Which program runs with the key of which validator.
const NETS: [(&str, [NodeImpl; 6]); 3] = [
    ("allgo", [G; 6]),
    ("allrs", [R; 6]),
    ("mixed", [G, R, G, R, G, R]),
];

/// Checks what the two programs print for the same rollback. One line differs on purpose: Rust
/// removes the consensus data of the periods that the target leaves unfinished on every start, so
/// the command may find nothing left to prune.
pub fn check_rollback_texts(cluster: &mut MixedCluster, phase: &str, go: &str, rs: &str) {
    let without = |t: &str| {
        t.lines()
            .filter(|l| !l.trim().starts_with("consensus:"))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let (go_line, rs_line) = (
        rollback_line(go, "consensus:"),
        rollback_line(rs, "consensus:"),
    );
    let known = rs_line == go_line || (go_line == "pruned" && rs_line == "unchanged");
    if without(go) != without(rs) || !known {
        cluster.record_finding(
            "HIGH",
            phase,
            "znnd rollback prints different texts",
            format!("go: {go:?} rs: {rs:?}"),
        );
    }
}

/// Why the chains of two nets are not the same, from the first momentum that differs.
enum Split {
    /// One net has no momentum in the slot of the other: the pillar with that key, which is a node
    /// of this kind, lost the slot.
    LostSlot(NodeImpl, String),
    /// Two different momentums for one slot.
    Different(String),
}

async fn find_split(
    cluster: &MixedCluster,
    from: u64,
    rpcs: &[RpcClient],
    net: usize,
) -> Result<Option<Split>> {
    let (a, b) = (&rpcs[0], &rpcs[6 * net]);
    let tip = a
        .frontier_momentum()
        .await?
        .height
        .min(b.frontier_momentum().await?.height);
    for h in from..=tip {
        let (x, y) = (a.momentum_at(h).await?, b.momentum_at(h).await?);
        if x.hash == y.hash {
            continue;
        }
        if x.timestamp != y.timestamp {
            // The earlier momentum is the one that the other net does not have.
            let (made, without) = if x.timestamp < y.timestamp {
                (&x, net)
            } else {
                (&y, 0)
            };
            let producer = made.producer.to_string();
            let Some(key) = cluster
                .nodes
                .iter()
                .position(|n| n.producer_addr.to_string() == producer)
            else {
                bail!("{PHASE}: momentum {h} of the unknown producer {producer}");
            };
            let (name, kinds) = NETS[without];
            return Ok(Some(Split::LostSlot(
                kinds[key],
                format!(
                    "{name}{} ({}) at h={h}, slot {}",
                    key + 1,
                    kinds[key],
                    made.timestamp
                ),
            )));
        }
        let question = json!({ "jsonrpc": "2.0", "id": 1, "method": "ledger.getDetailedMomentumsByHeight", "params": [h, 1] }).to_string();
        let (_, tx) = a.post_raw_body(&question).await?;
        let (_, ty) = b.post_raw_body(&question).await?;
        let path = cluster.work_dir.join(format!("SPLIT_h{h}.json"));
        std::fs::write(&path, format!("[{tx},{ty}]"))?;
        return Ok(Some(Split::Different(format!(
            "h={h}, slot {}, {} against {}: {} (both in {path:?})",
            x.timestamp,
            a.name,
            b.name,
            first_difference(&tx, &ty)
        ))));
    }
    Ok(None)
}

/// Whether a block that is sent at `now` is with every node before the next momentum, when they were
/// asked for their frontiers at `asked` (in milliseconds). Not in another slot, and not when less
/// than 4 s of it are left.
fn in_time_for_all(asked: i64, now: i64) -> bool {
    let (slot, into) = slot_of(now);
    slot == slot_of(asked).0 && (300..=6_000).contains(&into)
}

/// Waits for a moment at which a block reaches every node before the next momentum: all have the
/// same frontier, and more than a third of the slot is left. A block that comes when a slot begins
/// would be in the momentum of one net and not in that of another. `false`: the nodes have no common
/// frontier for 25 s, so the nets are no longer the same.
async fn wait_until_a_block_reaches_all(rpcs: &[RpcClient]) -> bool {
    let until = Instant::now() + Duration::from_secs(25);
    loop {
        let asked = now_ms();
        // Their answers can take a while, so the time counts before and after them.
        if in_time_for_all(asked, asked)
            && same_frontier(rpcs).await.is_some()
            && in_time_for_all(asked, now_ms())
        {
            return true;
        }
        if Instant::now() > until {
            return false;
        }
        sleep(Duration::from_millis(50)).await;
    }
}

/// Runs the three nets up to `until`, with the same user blocks for all. `Ok(false)`: a net lost a
/// slot that the others have, which is now in `lost`.
async fn run_nets(
    cluster: &mut MixedCluster,
    nodes: &mut [SideNode],
    seed: u64,
    from: u64,
    until: u64,
    lost: &mut Vec<(NodeImpl, String)>,
) -> Result<bool> {
    // All nodes start when it is too late for the momentum of the slot, which its pillar may make
    // in the first 3 s only, and have the rest of the slot to find each other. What a pillar does
    // that starts earlier shows [`own_slot`].
    until_into_a_slot(4_000).await;
    for n in nodes.iter_mut() {
        n.start()?;
    }
    let rpcs: Vec<RpcClient> = nodes.iter().map(|n| n.rpc.clone()).collect();
    let mut rng = StdRng::seed_from_u64(seed ^ 0x5A3E);
    let accounts = cluster.users[0..16].to_vec();
    let started = Instant::now();
    let mut last = from;
    let mut sent = 0;
    loop {
        for n in nodes.iter_mut() {
            if !n.is_running() {
                bail!("{PHASE}: {} ended (see {:?})", n.name, n.log);
            }
        }
        let frontier = match same_frontier(&rpcs).await {
            Some(m) if m.height > last => m,
            _ => {
                // Does a net have another chain, or is it only not there yet?
                for net in [1usize, 2] {
                    if let Ok(Some(split)) = find_split(cluster, from, &rpcs, net).await {
                        match split {
                            Split::LostSlot(kind, text) => {
                                println!("    One net lost a slot that the others have: {text}.");
                                lost.push((kind, text));
                                return Ok(false);
                            }
                            Split::Different(text) => {
                                cluster.record_finding(
                                    "CRITICAL",
                                    PHASE,
                                    "Pillars of the two kinds make different momentums",
                                    text,
                                );
                                bail!("{PHASE}: the chains are not the same");
                            }
                        }
                    }
                }
                if started.elapsed() > Duration::from_secs(900) {
                    bail!("{PHASE}: the nets stand still after h={last}");
                }
                sleep(Duration::from_millis(250)).await;
                continue;
            }
        };
        last = frontier.height;
        if last >= until {
            println!("    {sent} user blocks went to each net.");
            return Ok(true);
        }
        // This can take longer than a slot, as an account without plasma has to work for its block.
        let round = traffic::blocks(&rpcs[0], &mut rng, &accounts, last).await?;
        for block in round {
            if !wait_until_a_block_reaches_all(&rpcs).await {
                break;
            }
            let answers = join_all(
                [0usize, 6, 12]
                    .iter()
                    .map(|&i| rpcs[i].publish_block(&block))
                    .collect(),
            )
            .await;
            let texts: Vec<String> = answers
                .into_iter()
                .map(|a| match a {
                    Ok(Ok(())) => "accepted".to_owned(),
                    Ok(Err(e)) => e.to_string(),
                    Err(e) => format!("no answer: {e}"),
                })
                .collect();
            if texts.iter().any(|t| t != &texts[0]) {
                cluster.record_finding(
                    "CRITICAL",
                    PHASE,
                    "The nets answer the same block differently",
                    format!("block {} at h={last}: {texts:?}", block.hash),
                );
            }
            sent += 1;
        }
    }
}

/// Waits until `ms` milliseconds of the next slot are over, and returns the time of that slot.
async fn until_into_a_slot(ms: i64) -> i64 {
    let now = now_ms();
    let slot = (now.div_euclid(10_000) + 1) * 10_000;
    sleep(Duration::from_millis((slot + ms - now) as u64)).await;
    slot / 1000
}

/// Whether the chain of a node has the momentum of `slot` (in seconds). It is asked until it has, or
/// until 9 s of the slot are over: a node that has just started may not answer at once.
async fn made_slot(rpc: &RpcClient, slot: i64) -> Result<bool> {
    loop {
        let in_time = now_ms() < slot * 1000 + 9_000;
        match rpc.frontier_momentum().await {
            Ok(mut m) => {
                // An answer that took long can be of a later slot.
                while m.timestamp > slot {
                    m = rpc.momentum_at(m.height - 1).await?;
                }
                if m.timestamp == slot || !in_time {
                    return Ok(m.timestamp == slot);
                }
            }
            Err(e) if !in_time => {
                bail!("{PHASE}: {} does not answer in its slot: {e}", rpc.name)
            }
            Err(_) => {}
        }
        sleep(Duration::from_millis(100)).await;
    }
}

/// Starts a pillar in its own slot. go-zenon-v1 looks every 250 ms whose slot it is, so the pillar
/// makes the momentum of the slot that it is started in, when 3 s of it are not over.
///
/// Each kind runs alone with a genesis that has one pillar, which has all slots.
async fn own_slot(cluster: &mut MixedCluster) -> Result<()> {
    let mut genesis: Value =
        serde_json::from_str(&std::fs::read_to_string(&cluster.genesis_path)?)?;
    let pillars = genesis
        .pointer_mut("/PillarConfig/Pillars")
        .and_then(Value::as_array_mut)
        .ok_or_else(|| anyhow!("genesis without pillars"))?;
    let stakes: u64 = pillars[1..]
        .iter()
        .filter_map(|p| p["Amount"].as_u64())
        .sum();
    pillars.truncate(1);
    // The other stakes go to an account that has nothing to do with them.
    let owner = cluster.users[0].address.to_string();
    let znn = crate::rpc_client::znn().to_string();
    for block in genesis["GenesisBlocks"]["Blocks"]
        .as_array_mut()
        .into_iter()
        .flatten()
    {
        let sign = match block["Address"].as_str() {
            Some(a) if a == PILLAR_CONTRACT.to_string() => -1,
            Some(a) if a == owner => 1,
            _ => continue,
        };
        let balance = &mut block["BalanceList"][&znn];
        let had = balance.as_i64().unwrap_or(0);
        *balance = json!(had + sign * stakes as i64);
    }
    genesis["GenesisTimestampSec"] = json!(now_ms() / 10_000 * 10 - 60);
    let path = cluster.work_dir.join("genesis-one-pillar.json");
    std::fs::write(&path, serde_json::to_string_pretty(&genesis)?)?;

    let mut nodes = [
        cluster.side_node("lone-go", G, 0, Some(0))?,
        cluster.side_node("lone-rs", R, 1, Some(0))?,
    ];
    for n in &mut nodes {
        n.use_genesis(&path);
        n.configure(&[], "")?;
    }
    let mut made: [Vec<bool>; 2] = Default::default();
    for ms in [300, 1_000, 1_700] {
        let slot = until_into_a_slot(ms).await;
        for n in &mut nodes {
            n.start()?;
        }
        let there = join_all(nodes.iter().map(|n| made_slot(&n.rpc, slot)).collect()).await;
        for (there, made) in there.into_iter().zip(&mut made) {
            made.push(there?);
        }
        stop_nodes(&mut nodes);
    }
    println!("  A pillar that is started 0.3, 1.0 and 1.7 s into its own slot makes the momentum of that slot: Go {:?}, Rust {:?}.", made[0], made[1]);
    if !made.iter().flatten().any(|made| *made) {
        bail!(
            "{PHASE}: no pillar that was started in its own slot made it, so nothing was compared"
        );
    }
    if made[0] != made[1] {
        cluster.record_finding(
            "HIGH",
            PHASE,
            "A pillar started in its own slot does not do the same",
            format!(
                "made the momentum of the slot: go {:?}, rs {:?}",
                made[0], made[1]
            ),
        );
    }
    Ok(())
}

/// Starts pillars that are behind the chain. The order of the producers in a tick depends on the
/// last momentum before the previous tick. go-zenon-v1 works it out anew every 250 ms, so a pillar
/// that did not have that momentum when it started makes its slots as soon as it has the chain.
///
/// Two nets, one of each kind: a source with the whole chain and the six pillars, which start from
/// genesis. In the same slots of the same tick both nets need the same producers.
async fn behind_the_chain(cluster: &mut MixedCluster, tip: u64) -> Result<()> {
    let mut nets: Vec<Vec<SideNode>> = Vec::new();
    for (n, (kind, label, chain)) in [(G, "go", 0usize), (R, "rs", 3)].into_iter().enumerate() {
        let mut net = Vec::new();
        for i in 0..7usize {
            let node = cluster.side_node(
                &format!("late-{label}{i}"),
                kind,
                (n * 7 + i) as u16,
                i.checked_sub(1),
            )?;
            net.push(node);
        }
        copy_chain(&cluster.nodes[chain].data_dir, &net[0].data_dir)?;
        for (i, node) in net.iter().enumerate() {
            let peers: Vec<&SideNode> = net
                .iter()
                .enumerate()
                .filter(|(j, _)| *j != i)
                .map(|(_, p)| p)
                .collect();
            // At genesis the spork of libp2p does not count yet.
            node.configure(&peers, "libp2p")?;
        }
        net[0].start()?;
        nets.push(net);
    }

    // The start, two slots to take the chain and the slots that are compared are in one tick.
    let left = |now: i64| TICK_SEC - (now - cluster.genesis_time()).rem_euclid(TICK_SEC);
    let need = 10 * (2 + LATE_SLOTS) + 10;
    let rest = left(now_ms() / 1000);
    if rest < need + 10 {
        sleep(Duration::from_secs(rest as u64)).await;
    }
    let slot = until_into_a_slot(4_000).await;
    for node in nets.iter_mut().flat_map(|net| &mut net[1..]) {
        node.start()?;
    }
    let from = slot + 20;
    let until = from + 10 * LATE_SLOTS;
    sleep(Duration::from_millis(
        (until * 1000 - 2_000 - now_ms()).max(0) as u64,
    ))
    .await;

    // Slot and producer of the momentums that the pillars made in the compared slots.
    let mut made: Vec<Vec<(i64, String)>> = Vec::new();
    for net in &nets {
        let rpc = &net[1].rpc;
        let end = rpc.frontier_momentum().await?.height;
        if end < tip {
            bail!(
                "{PHASE}: {} has h={end}, not the whole chain to h={tip}",
                net[1].name
            );
        }
        let mut slots = Vec::new();
        for h in tip + 1..=end {
            let m = rpc.momentum_at(h).await?;
            if (from..until).contains(&(m.timestamp as i64)) {
                slots.push(((m.timestamp as i64 - from) / 10, m.producer.to_string()));
            }
        }
        made.push(slots);
    }
    let slots = |of: &[(i64, String)]| of.iter().map(|(s, _)| *s).collect::<Vec<_>>();
    let (go, rs) = (slots(&made[0]), slots(&made[1]));
    println!("  Pillars that start {tip} momentums behind the chain make, of the next {LATE_SLOTS} slots of the same tick: Go {go:?}, Rust {rs:?}.");
    if go.is_empty() {
        bail!("{PHASE}: the Go pillars that started behind the chain made nothing");
    }
    if made[0] != made[1] {
        cluster.record_finding(
            "HIGH",
            PHASE,
            "Pillars that start behind the chain do not make the same slots",
            format!("(slot, producer): go {:?}, rs {:?}", made[0], made[1]),
        );
    }
    for net in &mut nets {
        stop_nodes(net);
    }
    Ok(())
}

/// Slots that a pillar lost although its net was whole. There should be none. A busy machine can
/// make a node of either kind too late, but if only Rust nodes lose slots, it is not the machine.
fn report_lost_slots(cluster: &mut MixedCluster, lost: &[(NodeImpl, String)]) {
    let of = |kind| lost.iter().filter(|(k, _)| *k == kind).count();
    println!(
        "    Slots that a pillar of a whole net lost: Go {}, Rust {}.",
        of(G),
        of(R)
    );
    if of(R) > 0 {
        let all: Vec<_> = lost.iter().map(|(_, text)| text.as_str()).collect();
        cluster.record_finding(
            "HIGH",
            PHASE,
            "Rust pillars of a whole net lost slots",
            all.join(", "),
        );
    }
}

/// What every pillar made between two heights: momentums, contract receives and `Update()` calls.
async fn who_made_what(cluster: &MixedCluster, rpc: &RpcClient, from: u64, to: u64) -> Result<()> {
    let update = encode_base64_std(
        &ABI_COMMON
            .pack_method(UPDATE_METHOD_NAME, &[])
            .map_err(|e| anyhow!("pack Update: {e}"))?,
    );
    let page: Value = rpc
        .call(
            "ledger.getDetailedMomentumsByHeight",
            json!([from, to - from + 1]),
        )
        .await?;
    let mut table: Vec<(String, [usize; 3])> = cluster
        .nodes
        .iter()
        .map(|n| (n.producer_addr.to_string(), [0; 3]))
        .collect();
    let mut updates = Vec::new();
    for item in page
        .get("list")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let producer = item
            .pointer("/momentum/producer")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let height = item
            .pointer("/momentum/height")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let Some((_, made)) = table.iter_mut().find(|(a, _)| a == producer) else {
            bail!("{PHASE}: momentum {height} of the unknown producer {producer}");
        };
        made[0] += 1;
        for b in item
            .get("blocks")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if b.get("blockType").and_then(Value::as_u64) == Some(5) {
                made[1] += 1;
            }
            if b.get("data").and_then(Value::as_str) == Some(&update) {
                made[2] += 1;
                updates.push(height);
            }
        }
    }
    for (n, (_, [momentums, receives, called])) in cluster.nodes.iter().zip(&table) {
        println!("      key of {}: {momentums} momentums, {receives} contract receives, {called} calls of Update()", n.name);
    }
    println!("      Update() was called in the momentums {updates:?}");
    if updates.is_empty() {
        bail!("{PHASE}: no pillar called Update() between h={from} and h={to}");
    }
    Ok(())
}

pub async fn run_phase_9(cluster: &mut MixedCluster, seed: u64) -> Result<()> {
    println!("\n=== {PHASE} ===");
    let tip = cluster.stop_in_step(PHASE).await?;
    cluster.assert_validators_same_state(PHASE, "before-phase-9")?;
    own_slot(cluster).await?;
    behind_the_chain(cluster, tip).await?;

    // Chains for the nets: at most a few momentums below the first update.
    let mut masters = [
        cluster.side_node("master-go", G, 18, None)?,
        cluster.side_node("master-rs", R, 18, None)?,
    ];
    copy_chain(&cluster.nodes[0].data_dir, &masters[0].data_dir)?;
    copy_chain(&cluster.nodes[3].data_dir, &masters[1].data_dir)?;
    let mut from = tip;
    if tip > FIRST_UPDATE - BEFORE {
        from = FIRST_UPDATE - BEFORE;
        let mut texts = Vec::new();
        for m in &mut masters {
            m.configure(&[], "")?;
            texts.push(m.rollback(from)?);
        }
        check_rollback_texts(cluster, PHASE, &texts[0], &texts[1]);
        cluster.assert_same_state(
            PHASE,
            "masters",
            &[masters[0].stopped(), masters[1].stopped()],
        )?;
        println!("  Copies of go1 and rs1 rolled back from h={tip} to h={from}.");
    }

    let last_update = cluster.epoch_0_update_time() + 10;
    let start_at = last_update - 10 * (FIRST_UPDATE - from) as i64;
    let wait = start_at - now_ms() / 1000;
    if wait > 0 {
        println!(
            "  Waiting {wait}s, until the updates at h={FIRST_UPDATE} find epoch 0 complete..."
        );
        sleep(Duration::from_secs(wait as u64)).await;
    }

    let until = FIRST_UPDATE + AFTER;
    let mut lost = Vec::new();
    for attempt in 1..=ATTEMPTS {
        println!("  [{attempt}] Three nets with the same six keys (6 Go, 6 Rust, 3 + 3) continue from h={from} to h={until}...");
        let mut nodes = Vec::new();
        for (n, (net, kinds)) in NETS.iter().enumerate() {
            for (i, kind) in kinds.iter().enumerate() {
                let node = cluster.side_node(
                    &format!("{net}{}", i + 1),
                    *kind,
                    (n * 6 + i) as u16,
                    Some(i),
                )?;
                let master = if *kind == G { &masters[0] } else { &masters[1] };
                copy_chain(&master.data_dir, &node.data_dir)?;
                nodes.push(node);
            }
        }
        for net in nodes.chunks(6) {
            for (i, node) in net.iter().enumerate() {
                let peers: Vec<&SideNode> = net
                    .iter()
                    .enumerate()
                    .filter(|(j, _)| *j != i)
                    .map(|(_, p)| p)
                    .collect();
                node.configure(&peers, "")?;
            }
        }
        if !run_nets(cluster, &mut nodes, seed, from, until, &mut lost).await? {
            stop_nodes(&mut nodes);
            continue;
        }
        let rpcs: Vec<RpcClient> = nodes.iter().map(|n| n.rpc.clone()).collect();
        quiet_frontier(&rpcs, Duration::from_secs(60)).await?;
        println!("    The six pillars made the same chain in all three nets:");
        who_made_what(cluster, &rpcs[0], from + 1, until).await?;
        cluster.compare_answers(PHASE, &rpcs).await?;
        // Ended between two momentums, so all have the same last one.
        cluster.wait_between_momentums(&rpcs).await?;
        let late = stop_nodes(&mut nodes);
        if !late.is_empty() {
            cluster.record_finding(
                "HIGH",
                PHASE,
                "Nodes did not end on SIGTERM",
                late.join(", "),
            );
        }
        let some: Vec<_> = [0usize, 6, 12, 13]
            .iter()
            .map(|&i| nodes[i].stopped())
            .collect();
        cluster.assert_same_state(PHASE, "three-nets", &some)?;
        report_lost_slots(cluster, &lost);
        println!(
            "  [OK] Go, Rust and mixed pillars made the same chain from h={from} to h={until}."
        );
        return Ok(());
    }
    report_lost_slots(cluster, &lost);
    cluster.record_finding(
        "HIGH",
        PHASE,
        "The nets lost different slots in every attempt",
        format!("{ATTEMPTS} attempts"),
    );
    bail!("{PHASE}: no attempt gave three nets with the same slots");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_block_is_not_sent_when_the_answers_took_too_long() {
        let slot = 1_798_479_480_000;
        assert!(in_time_for_all(slot + 300, slot + 300));
        assert!(in_time_for_all(slot + 300, slot + 6_000));
        // The next momentum is near.
        assert!(!in_time_for_all(slot + 5_900, slot + 6_001));
        // The frontiers are those of an earlier slot.
        assert!(!in_time_for_all(slot + 5_900, slot + 10_500));
        assert!(!in_time_for_all(slot, slot + 299));
    }
}
