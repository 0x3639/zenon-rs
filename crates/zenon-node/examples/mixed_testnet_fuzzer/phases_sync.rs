//! Phase 10: a chain taken from only the other kind of node.
//!
//! Pairs of nodes that know nothing of any other node: the source has a copy of the chain of a
//! validator, the taker starts from genesis or from a chain that `znnd rollback` cut short. Both
//! are without a producer, so the chain stands still and every answer can be compared.

use std::time::Duration;

use serde_json::{json, Value};

use crate::cluster::{MixedCluster, NodeImpl};
use crate::nets::{copy_chain, stop_nodes, SideNode};
use crate::phases_same_chain::check_rollback_texts;
use crate::rpc_client::RpcClient;
use crate::shim::Result;

const PHASE: &str = "Phase10-SyncFromTheOtherKind";
/// Momentums that the rollback takes away: more than the cache can undo (100).
const ROLLED_BACK: u64 = 120;

/// The validators do not run and have the same chain (phase 9 leaves them so).
pub async fn run_phase_10(cluster: &mut MixedCluster) -> Result<()> {
    println!("\n=== {PHASE} ===");
    let tip = cluster.stop_in_step(PHASE).await?;
    let (go_chain, rs_chain) = (
        cluster.nodes[0].data_dir.clone(),
        cluster.nodes[3].data_dir.clone(),
    );

    // Source, taker, backend and whether the taker keeps a part of the chain.
    let pairs = [
        ("go-src-a", "rs-new-a", NodeImpl::Rust, "legacy", false),
        ("rs-src-b", "go-new-b", NodeImpl::Go, "legacy", false),
        ("go-src-c", "rs-new-c", NodeImpl::Rust, "libp2p", false),
        ("rs-src-d", "go-new-d", NodeImpl::Go, "libp2p", false),
        ("go-src-e", "rs-cut-e", NodeImpl::Rust, "libp2p", true),
        ("rs-src-f", "go-cut-f", NodeImpl::Go, "libp2p", true),
    ];
    let mut nodes: Vec<SideNode> = Vec::new();
    let mut texts: Vec<(NodeImpl, String)> = Vec::new();
    for (i, (source, taker, kind, backend, cut)) in pairs.iter().enumerate() {
        let (other, chain, own_chain) = match kind {
            NodeImpl::Rust => (NodeImpl::Go, &go_chain, &rs_chain),
            NodeImpl::Go => (NodeImpl::Rust, &rs_chain, &go_chain),
        };
        let source = cluster.side_node(source, other, 2 * i as u16, None)?;
        copy_chain(chain, &source.data_dir)?;
        source.configure(&[], backend)?;
        let taker = cluster.side_node(taker, *kind, 2 * i as u16 + 1, None)?;
        taker.configure(&[&source], backend)?;
        if *cut {
            copy_chain(own_chain, &taker.data_dir)?;
            texts.push((*kind, taker.rollback(tip - ROLLED_BACK)?));
        }
        nodes.push(source);
        nodes.push(taker);
    }
    let text = |k: NodeImpl| {
        texts
            .iter()
            .find(|(t, _)| *t == k)
            .map(|(_, t)| t.clone())
            .expect("a taker of each kind is rolled back")
    };
    check_rollback_texts(cluster, PHASE, &text(NodeImpl::Go), &text(NodeImpl::Rust));
    let cut: Vec<_> = [9usize, 11].iter().map(|&i| nodes[i].stopped()).collect();
    cluster.assert_same_state(PHASE, "rolled-back", &cut)?;

    println!(
        "  Six pairs without any other peer: four takers start from genesis (two over legacy devp2p, two over libp2p), two from h={}...",
        tip - ROLLED_BACK
    );
    for n in &mut nodes {
        n.start()?;
    }
    for pair in 0..pairs.len() {
        let (source, taker) = (&nodes[2 * pair], &nodes[2 * pair + 1]);
        taker.rpc.wait_height(tip, Duration::from_secs(240)).await?;
        let info: Value = taker.rpc.call("stats.networkInfo", json!([])).await?;
        let peers: Vec<&str> = info
            .get("peers")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|p| p.get("name").and_then(Value::as_str))
            .collect();
        if peers != [source.name.as_str()] {
            bail!(
                "{PHASE}: {} has the peers {peers:?}, not only {}",
                taker.name,
                source.name
            );
        }
        println!(
            "    {} ({}) has h={tip} from {} ({}) over {}.",
            taker.name, taker.kind, source.name, source.kind, pairs[pair].3
        );
    }
    let rpcs: Vec<RpcClient> = nodes.iter().map(|n| n.rpc.clone()).collect();
    cluster.compare_answers(PHASE, &rpcs).await?;
    let late = stop_nodes(&mut nodes);
    if !late.is_empty() {
        cluster.record_finding(
            "HIGH",
            PHASE,
            "Nodes did not end on SIGTERM",
            late.join(", "),
        );
    }
    let mut all = vec![(cluster.nodes[0].name.clone(), NodeImpl::Go, go_chain)];
    all.extend(nodes.iter().skip(1).step_by(2).map(SideNode::stopped));
    cluster.assert_same_state(PHASE, "synced", &all)?;
    println!("  [OK] Each kind took the whole chain 1..{tip} from only the other kind, over both P2P stacks and after a rollback of {ROLLED_BACK}.");

    // The validators go on after their long halt.
    cluster.start_all()?;
    cluster.converge(PHASE, tip + 3).await?;
    println!("  [OK] The six validators resumed after the halt.");
    Ok(())
}
