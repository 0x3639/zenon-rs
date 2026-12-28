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

/// The slots from the first momentum to the last one of `momentums` (their height and producer by
/// their time). `elected` says whose a slot is.
fn slots_of(
    mut momentums: BTreeMap<i64, (u64, Address)>,
    elected: impl Fn(i64) -> Result<Address>,
) -> Result<Vec<Slot>> {
    let ends = momentums.keys().next().zip(momentums.keys().next_back());
    let Some((&first, &last)) = ends else {
        bail!("no momentum after genesis");
    };
    let mut slots = Vec::new();
    let mut height = 1;
    for time in (first..=last).step_by(SLOT_SEC as usize) {
        let elected = elected(time)?;
        let here = momentums.remove(&time);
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
    if !momentums.is_empty() {
        bail!("{} momentums do not lie on a slot", momentums.len());
    }
    Ok(slots)
}

/// The slots of a chain, which is opened as a node opens it. That may write, so `data_dir` is a
/// copy.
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
        let mut momentums = BTreeMap::new();
        for height in 2..=store.get_frontier_identifier()?.height {
            let m = store
                .get_momentum_by_height(height)?
                .ok_or_else(|| anyhow!("no momentum at h={height}"))?;
            momentums.insert(m.timestamp_unix as i64, (height, m.producer()));
        }
        slots_of(momentums, |time| {
            let time = unix_secs_to_system_time(time);
            Ok(node.consensus().get_momentum_producer(time)?)
        })
    };
    let slots = read();
    node.close_unstarted()?;
    slots
}

/// What [`count`] has to know of a validator.
struct Validator<'a> {
    name: &'a str,
    kind: NodeImpl,
    producer: Address,
    lives: &'a [Life],
}

/// What the pillars of one kind did with their slots.
#[derive(Debug, Default, PartialEq, Eq)]
struct Count {
    made: usize,
    lost: Vec<String>,
}

/// The slots of the Go and of the Rust pillars in which the net was whole.
fn count(slots: &[Slot], validators: &[Validator]) -> [Count; 2] {
    let mut counts = [Count::default(), Count::default()];
    for slot in slots {
        let whole = |v: &Validator| v.lives.iter().any(|l| l.covers(slot.time));
        if !validators.iter().all(whole) {
            continue;
        }
        // Phase 3 registers a pillar that nobody runs.
        let Some(v) = validators.iter().find(|v| v.producer == slot.elected) else {
            continue;
        };
        let count = &mut counts[usize::from(v.kind == NodeImpl::Rust)];
        if slot.made {
            count.made += 1;
        } else {
            let text = format!("{} at {} after h={}", v.name, slot.time, slot.height);
            count.lost.push(text);
        }
    }
    counts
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

        let validators: Vec<_> = self
            .nodes
            .iter()
            .map(|n| Validator {
                name: &n.name,
                kind: n.kind,
                producer: n.producer_addr,
                lives: &n.lives,
            })
            .collect();
        let [go, rust] = count(&slots, &validators);
        println!(
            "\n  Slots while the net of the six validators was whole: Go made {} and lost {}, Rust made {} and lost {}.",
            go.made,
            go.lost.len(),
            rust.made,
            rust.lost.len()
        );
        for text in go.lost.iter().chain(&rust.lost) {
            println!("    Lost: {text}");
        }
        if !rust.lost.is_empty() {
            self.record_finding(
                "HIGH",
                "Slots",
                "Rust pillars of a whole net lost slots",
                rust.lost.join(", "),
            );
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use zenon_common::types::pub_key_to_address;

    use super::*;

    const NAMES: [&str; 6] = ["go1", "go2", "go3", "rs1", "rs2", "rs3"];
    /// Whose slots come after those of the six validators: a pillar that nobody runs.
    const NOBODY: usize = 6;

    fn pillar(i: usize) -> Address {
        pub_key_to_address(&[i as u8])
    }

    /// The slots 0, 10, 20 and so on go round among the seven pillars.
    fn elected(time: i64) -> Address {
        pillar(time as usize / 10 % 7)
    }

    /// A chain of 28 slots without the momentums at the times in `missing`.
    fn chain(missing: &[i64]) -> BTreeMap<i64, (u64, Address)> {
        (0..28)
            .map(|i| i * SLOT_SEC)
            .filter(|t| elected(*t) != pillar(NOBODY) && !missing.contains(t))
            .zip(2..)
            .map(|(t, h)| (t, (h, elected(t))))
            .collect()
    }

    fn life(settled: Option<i64>, until: Option<i64>, knows_all: bool) -> Life {
        Life {
            settled,
            until,
            knows_all,
        }
    }

    /// Counts the slots of `chain(missing)` for six validators that lived as `lives` says.
    fn counted(missing: &[i64], lives: impl Fn(usize) -> Vec<Life>) -> [Count; 2] {
        let slots = slots_of(chain(missing), |t| Ok(elected(t))).expect("a chain");
        let lives: Vec<_> = (0..6).map(lives).collect();
        let validators: Vec<_> = (0..6)
            .map(|i| Validator {
                name: NAMES[i],
                kind: [NodeImpl::Go, NodeImpl::Rust][i / 3],
                producer: pillar(i),
                lives: &lives[i],
            })
            .collect();
        count(&slots, &validators)
    }

    fn whole(_: usize) -> Vec<Life> {
        vec![life(Some(0), None, true)]
    }

    #[test]
    fn a_whole_net_without_a_gap_has_lost_nothing() {
        let [go, rust] = counted(&[], whole);
        assert_eq!((go.made, rust.made), (12, 12));
        assert_eq!((go.lost, rust.lost), (vec![], vec![]));
    }

    #[test]
    fn a_slot_that_a_pillar_of_a_whole_net_lost_is_found() {
        // The third slot of each round is go3's, the fifth one rs2's.
        let [go, rust] = counted(&[110], whole);
        assert_eq!((go.made, rust.made), (12, 11));
        assert!(go.lost.is_empty());
        assert_eq!(rust.lost, ["rs2 at 110 after h=11"]);

        let [go, rust] = counted(&[90], whole);
        assert_eq!((go.made, rust.made), (11, 12));
        assert_eq!(go.lost, ["go3 at 90 after h=9"]);
        assert!(rust.lost.is_empty());
    }

    #[test]
    fn a_slot_in_a_fork_is_not_counted() {
        // All six are stopped at 95, make two forks until 165, and have one chain again at 180.
        let fork = |_| {
            vec![
                life(Some(0), Some(95), true),
                life(None, Some(165), false),
                life(Some(180), None, true),
            ]
        };
        let [go, rust] = counted(&[110, 120], fork);
        assert_eq!((go.lost, rust.lost), (vec![], vec![]));
        // 0 to 70 are left (the slot at 80 may end after the stop), and 180 to 260, the last momentum.
        assert_eq!((go.made, rust.made), (4 + 3, 3 + 5));
        let [_, rust] = counted(&[40, 110, 190], fork);
        assert_eq!(rust.lost, ["rs2 at 40 after h=5", "rs3 at 190 after h=16"]);
    }

    #[test]
    fn one_validator_that_is_away_is_enough_for_a_slot_not_to_count() {
        let settled_late = |i| vec![life(Some(if i == 0 { 111 } else { 0 }), None, true)];
        assert!(counted(&[110], settled_late)[1].lost.is_empty());
        let on_an_island = |i| vec![life(Some(0), None, i != 0)];
        assert_eq!(counted(&[110], on_an_island), <[Count; 2]>::default());
    }

    #[test]
    fn a_chain_that_does_not_fit_the_elections_is_refused() {
        let mut wrong = chain(&[]);
        wrong.insert(110, (12, pillar(0)));
        assert!(slots_of(wrong, |t| Ok(elected(t))).is_err());
        let mut off = chain(&[]);
        off.insert(115, (12, pillar(4)));
        assert!(slots_of(off, |t| Ok(elected(t))).is_err());
        assert!(slots_of(BTreeMap::new(), |t| Ok(elected(t))).is_err());
    }
}
