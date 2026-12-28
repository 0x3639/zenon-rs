//! The slots that a pillar of a whole net lost.
//!
//! A slot without a momentum leaves no trace in the answers of the nodes: the chain just goes on
//! with the next one. So this looks for them after the run, in the chain that the validators made.
//! Whose slot it was is asked of the consensus code on a copy of the chain. A pillar may lose its
//! slot while nodes start, end or do not know each other. From the time on at which all six have been
//! seen with the same chain until one of them is stopped, a loss is an error of the pillar.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use serde_json::Value;
use zenon_common::time::unix_secs_to_system_time;
use zenon_common::types::Address;
use zenon_node::zenon::{Zenon, ZenonConfig, ZenonImpl};

use crate::cluster::{MixedCluster, NodeImpl};
use crate::compare::now_ms;
use crate::nets::copy_chain;
use crate::shim::{Context, Result};

/// Seconds of a slot.
const SLOT_SEC: i64 = 10;

/// One life of the process of a validator.
#[derive(Debug)]
pub struct Life {
    /// When the suite first saw that it has the same chain as the others.
    settled: Option<i64>,
    /// When it was told to end.
    until: Option<i64>,
    /// Whether its configuration names all other validators.
    knows_all: bool,
}

impl Life {
    /// The life that begins now with the configuration in `data_dir`.
    pub fn begin(data_dir: &Path, others: usize) -> Result<Self> {
        let path = data_dir.join("config.json");
        let text = fs::read(&path).with_context(|| format!("read {path:?}"))?;
        let config: Value = serde_json::from_slice(&text)?;
        let known = config
            .pointer("/Net/BootstrapPeers")
            .and_then(Value::as_array)
            .map_or(0, Vec::len);
        Ok(Self {
            settled: None,
            until: None,
            knows_all: known >= others,
        })
    }

    pub fn settle(&mut self) {
        self.settled.get_or_insert(now_ms() / 1000);
    }

    pub fn end(&mut self) {
        self.until.get_or_insert(now_ms() / 1000);
    }

    fn covers(&self, slot: i64) -> bool {
        self.knows_all
            && self.settled.is_some_and(|settled| settled <= slot)
            && self.until.is_none_or(|until| slot + 2 * SLOT_SEC <= until)
    }
}

/// A slot between two momentums of a chain: whose it was, and the height of the momentum in it, or
/// of the one before it.
struct Slot {
    time: i64,
    elected: Address,
    made: bool,
    height: u64,
}

/// The slots from the first momentum after genesis to the last one. The chain is opened as a node
/// opens it, which may write, so `data_dir` is a copy.
fn read_slots(data_dir: &Path, genesis: &Path) -> Result<Vec<Slot>> {
    let node = ZenonImpl::new(ZenonConfig {
        data_dir: data_dir.to_path_buf(),
        genesis_file: genesis.to_string_lossy().into_owned(),
        ..ZenonConfig::default()
    })?;
    let read = || {
        let store = node
            .chain()
            .get_frontier_momentum_store()
            .ok_or_else(|| anyhow!("no frontier in {data_dir:?}"))?;
        let mut made = BTreeMap::new();
        for height in 2..=store.get_frontier_identifier()?.height {
            let m = store
                .get_momentum_by_height(height)?
                .ok_or_else(|| anyhow!("no momentum at h={height}"))?;
            made.insert(m.timestamp_unix as i64, (height, m.producer()));
        }
        let (Some(&first), Some(&last)) = (made.keys().next(), made.keys().next_back()) else {
            bail!("no momentum after genesis in {data_dir:?}");
        };
        let mut slots = Vec::new();
        let mut height = 1;
        for time in (first..=last).step_by(SLOT_SEC as usize) {
            let elected = node
                .consensus()
                .get_momentum_producer(unix_secs_to_system_time(time))?;
            let here = made.remove(&time);
            if let Some((h, producer)) = here {
                // Else the losses would be put down to the wrong pillars.
                if producer != elected {
                    bail!("h={h} was made by {producer}, but the slot was {elected}'s");
                }
                height = h;
            }
            slots.push(Slot {
                time,
                elected,
                made: here.is_some(),
                height,
            });
        }
        if !made.is_empty() {
            bail!("{} momentums do not lie on a slot", made.len());
        }
        Ok(slots)
    };
    let slots = read();
    node.close_unstarted()?;
    slots
}

impl MixedCluster {
    /// Counts the slots that the validators made and lost in this run while the net was whole. Only
    /// for nodes that do not run.
    pub fn report_slots(&mut self) -> Result<()> {
        let copy = self.work_dir.join("slots");
        if copy.exists() {
            fs::remove_dir_all(&copy)?;
        }
        copy_chain(&self.nodes[3].data_dir, &copy)?;
        let slots = read_slots(&copy, &self.genesis_path)?;
        fs::remove_dir_all(&copy)?;

        let mut made = [0, 0];
        let mut lost = [Vec::new(), Vec::new()];
        for slot in &slots {
            let whole =
                |n: &crate::cluster::ValidatorNode| n.lives.iter().any(|l| l.covers(slot.time));
            if !self.nodes.iter().all(whole) {
                continue;
            }
            // Phase 3 registers a pillar that nobody runs.
            let Some(n) = self.nodes.iter().find(|n| n.producer_addr == slot.elected) else {
                continue;
            };
            let kind = usize::from(n.kind == NodeImpl::Rust);
            if slot.made {
                made[kind] += 1;
            } else {
                lost[kind].push(format!(
                    "{} at {} after h={}",
                    n.name, slot.time, slot.height
                ));
            }
        }
        println!(
            "\n  Slots while the net of the six validators was whole: Go made {} and lost {}, Rust made {} and lost {}.",
            made[0],
            lost[0].len(),
            made[1],
            lost[1].len()
        );
        for text in lost.iter().flatten() {
            println!("    Lost: {text}");
        }
        if !lost[1].is_empty() {
            self.record_finding(
                "HIGH",
                "Slots",
                "Rust pillars of a whole net lost slots",
                lost[1].join(", "),
            );
        }
        Ok(())
    }
}
