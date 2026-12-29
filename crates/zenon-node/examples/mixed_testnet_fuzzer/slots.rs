//! The slots that a pillar of a whole net lost.
//!
//! A slot without a momentum leaves no trace in the answers of the nodes: the chain just goes on
//! with the next one. So this looks for them after the run, in the chain that the validators made.
//! Whose slot it was is asked of the consensus code on a copy of the chain. A pillar may lose its
//! slot while nodes start, end or do not know each other. From the time on at which all six know each
//! other and have the same chain ([`MixedCluster::wait_whole`]) until one of them is stopped, a loss
//! is an error of the pillar.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::Arc;

use serde_json::Value;
use zenon_common::time::unix_secs_to_system_time;
use zenon_common::types::{Address, Hash};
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
        self.settle_at(now_ms());
    }

    /// Up to the next full second: a slot that has begun does not count. The pillar may have made its
    /// momentum already, on the chain that it has just given up, and each slot is begun once.
    fn settle_at(&mut self, ms: i64) {
        self.settled.get_or_insert((ms + 999).div_euclid(1000));
    }

    pub fn end(&mut self) {
        self.until.get_or_insert(now_ms() / 1000);
    }

    fn covers(&self, slot: i64) -> bool {
        self.knows_all
            && self.settled.is_some_and(|settled| settled <= slot)
            && self.until.is_none_or(|until| slot + SLOT_SEC <= until)
    }
}

/// A slot of a chain: whose it was, and the height of the momentum in it, or of the one before it.
struct Slot {
    time: i64,
    elected: Address,
    made: bool,
    height: u64,
}

/// The slots from the first momentum to the last one of `momentums` (their height and producer by
/// their time), before that those that began at `from` or later, and after that those that have ended
/// at `until`. `elected` says whose a slot is.
fn slots_of(
    mut momentums: BTreeMap<i64, (u64, Address)>,
    from: Option<i64>,
    until: Option<i64>,
    elected: impl Fn(i64) -> Result<Address>,
) -> Result<Vec<Slot>> {
    let ends = momentums.keys().next().zip(momentums.keys().next_back());
    let Some((&first, &last)) = ends else {
        bail!("no momentum after genesis");
    };
    let earlier = from.map_or(0, |from| (first - from).max(0) / SLOT_SEC);
    let first = first - earlier * SLOT_SEC;
    let last = until.map_or(last, |until| last.max(until - SLOT_SEC));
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

/// Opens a chain as a node does. That may write, so `data_dir` is a copy.
fn open(data_dir: &Path, genesis: &Path) -> Result<Arc<ZenonImpl>> {
    Ok(ZenonImpl::new(ZenonConfig {
        data_dir: data_dir.to_path_buf(),
        genesis_file: genesis.to_string_lossy().into_owned(),
        ..ZenonConfig::default()
    })?)
}

/// The head of the chain in `data_dir`, a copy, and whose slots `times` are. The slots are the next
/// ones of the chain: an election needs the chain up to the tick before.
pub fn elected_at<const N: usize>(
    data_dir: &Path,
    genesis: &Path,
    times: [i64; N],
) -> Result<(Hash, [Address; N])> {
    let node = open(data_dir, genesis)?;
    let read = || {
        let store = node.chain().get_frontier_momentum_store();
        let store = store.ok_or_else(|| anyhow!("no frontier in {data_dir:?}"))?;
        let head = store.get_frontier_identifier()?.hash;
        let mut elected = [Address::ZERO; N];
        for (address, time) in elected.iter_mut().zip(times) {
            let time = unix_secs_to_system_time(time);
            *address = node.consensus().get_momentum_producer(time)?;
        }
        Ok((head, elected))
    };
    let elected = read();
    node.close_unstarted()?;
    elected
}

/// The slots of a chain. `data_dir` is a copy. `from` and `until`: see [`slots_of`].
fn read_slots(
    data_dir: &Path,
    genesis: &Path,
    from: Option<i64>,
    until: Option<i64>,
) -> Result<Vec<Slot>> {
    let node = open(data_dir, genesis)?;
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
        slots_of(momentums, from, until, |time| {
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

/// Since when the net of `validators` has been whole for the first time.
fn first_whole(validators: &[Validator]) -> Option<i64> {
    let since = |v: &Validator| {
        let whole = v.lives.iter().filter(|l| l.knows_all);
        whole.filter_map(|l| l.settled).min()
    };
    let all: Option<Vec<i64>> = validators.iter().map(since).collect();
    all?.into_iter().max()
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

/// What is wrong with the count of the Go and of the Rust pillars. `whole_run`: every phase from the
/// first one on has run, so both kinds had slots.
fn wrong_counts([go, rust]: &[Count; 2], whole_run: bool) -> Vec<(&'static str, String)> {
    let mut wrong = Vec::new();
    if !rust.lost.is_empty() {
        wrong.push((
            "Rust pillars of a whole net lost slots",
            rust.lost.join(", "),
        ));
    }
    if whole_run && (go.made == 0 || rust.made == 0) {
        let text = format!("Go made {} slots, Rust {}", go.made, rust.made);
        wrong.push(("Nothing was found out about the slots", text));
    }
    wrong
}

impl MixedCluster {
    /// Counts the slots that the validators made and lost in this run while the net was whole. Only
    /// for nodes that do not run. `whole_run`: see [`wrong_counts`].
    pub fn report_slots(&mut self, whole_run: bool) -> Result<()> {
        let copy = self.work_dir.join("slots");
        if copy.exists() {
            fs::remove_dir_all(&copy)?;
        }
        copy_chain(&self.nodes[3].data_dir, &copy)?;
        // The slots after the last momentum count too, unless nobody could make them.
        let ends = self.nodes.iter().filter_map(|n| n.lives.last()?.until);
        let until = ends.min().filter(|_| !self.halts);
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
        // The slot of genesis is nobody's.
        let from = first_whole(&validators).map(|from| from.max(self.genesis_time() + SLOT_SEC));
        let slots = read_slots(&copy, &self.genesis_path, from, until)?;
        fs::remove_dir_all(&copy)?;
        let counts = count(&slots, &validators);
        let wrong = wrong_counts(&counts, whole_run);
        let [go, rust] = counts;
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
        for (title, details) in wrong {
            self.record_finding("HIGH", "Slots", title, details);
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
        counted_until(missing, None, lives)
    }

    /// [`counted`] for a net that was stopped at `until`.
    fn counted_until(
        missing: &[i64],
        until: Option<i64>,
        lives: impl Fn(usize) -> Vec<Life>,
    ) -> [Count; 2] {
        let lives: Vec<_> = (0..6).map(lives).collect();
        let validators: Vec<_> = (0..6)
            .map(|i| Validator {
                name: NAMES[i],
                kind: [NodeImpl::Go, NodeImpl::Rust][i / 3],
                producer: pillar(i),
                lives: &lives[i],
            })
            .collect();
        let from = first_whole(&validators);
        let slots = slots_of(chain(missing), from, until, |t| Ok(elected(t))).expect("a chain");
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
    fn the_first_slots_of_a_whole_net_count_though_nobody_made_them() {
        let since = |whole_at| move |_| vec![life(Some(whole_at), None, true)];
        // The slots at 0, 30 and 40 are those of go1, rs1 and rs2.
        let missing = [0, 10, 20, 30, 40];
        let [go, rust] = counted(&missing, since(0));
        let lost = |name: &str, at: i64| format!("{name} at {at} after h=1");
        assert_eq!(go.lost, [lost("go1", 0), lost("go2", 10), lost("go3", 20)]);
        assert_eq!(rust.lost, [lost("rs1", 30), lost("rs2", 40)]);
        // Only those that began when the net was whole.
        let [go, rust] = counted(&missing, since(21));
        assert_eq!((go.lost.len(), rust.lost.len()), (0, 2));
        assert_eq!(counted(&missing, since(31))[1].lost, [lost("rs2", 40)]);
        assert!(counted(&missing, since(41))[1].lost.is_empty());
        // The last of the six that comes to the others decides, and a life among fewer does not count.
        let late = |i| vec![life(Some(i as i64 * 8), None, true)];
        assert_eq!(counted(&missing, late)[1].lost, [lost("rs2", 40)]);
        let split = |_| vec![life(Some(0), Some(25), false), life(Some(35), None, true)];
        assert_eq!(counted(&missing, split)[1].lost, [lost("rs2", 40)]);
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
        // 0 to 80 are left (the slot at 90 ends after the stop), and 180 to 260, the last momentum.
        assert_eq!((go.made, rust.made), (5 + 3, 3 + 5));
        let [_, rust] = counted(&[40, 110, 190], fork);
        assert_eq!(rust.lost, ["rs2 at 40 after h=5", "rs3 at 190 after h=16"]);
    }

    #[test]
    fn a_slot_that_began_before_the_net_was_whole_is_not_counted() {
        let whole_at = |ms| {
            move |_| {
                let mut life = life(None, None, true);
                life.settle_at(ms);
                vec![life]
            }
        };
        assert_eq!(counted(&[110], whole_at(110_000))[1].lost.len(), 1);
        assert!(counted(&[110], whole_at(110_001))[1].lost.is_empty());
        assert!(counted(&[110], whole_at(110_430))[1].lost.is_empty());
        // The next one counts.
        assert_eq!(counted(&[120], whole_at(110_430))[1].lost.len(), 1);
    }

    #[test]
    fn the_last_slot_before_a_stop_counts() {
        let stopped_at = |until| move |_| vec![life(Some(0), Some(until), true)];
        // The slot at 110 is over at 120.
        assert_eq!(counted(&[110], stopped_at(120))[1].lost.len(), 1);
        assert!(counted(&[110], stopped_at(119))[1].lost.is_empty());
    }

    #[test]
    fn a_slot_after_the_last_momentum_counts() {
        // rs2 has the slot at 250, rs3 that at 260, and then comes the pillar that nobody runs.
        let missing = [250, 260];
        let life = |_| vec![life(Some(0), Some(275), true)];
        let [go, rust] = counted_until(&missing, Some(275), life);
        assert_eq!(go.lost, [""; 0]);
        assert_eq!(
            rust.lost,
            ["rs2 at 250 after h=23", "rs3 at 260 after h=23"]
        );
        // Of a halted chain nobody could make them.
        assert!(counted(&missing, life)[1].lost.is_empty());
    }

    #[test]
    fn a_count_without_a_slot_is_a_finding() {
        let count = |made, lost: &[&str]| Count {
            made,
            lost: lost.iter().map(ToString::to_string).collect(),
        };
        let findings = |go, rust, whole| wrong_counts(&[go, rust], whole).len();
        assert_eq!(findings(count(9, &["go1 at 0"]), count(9, &[]), true), 0);
        assert_eq!(findings(count(9, &[]), count(9, &["rs1 at 30"]), true), 1);
        assert_eq!(findings(count(0, &[]), count(9, &[]), true), 1);
        assert_eq!(findings(count(9, &[]), count(0, &[]), true), 1);
        assert_eq!(findings(count(0, &[]), count(0, &[]), false), 0);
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
        assert!(slots_of(wrong, None, None, |t| Ok(elected(t))).is_err());
        let mut off = chain(&[]);
        off.insert(115, (12, pillar(4)));
        assert!(slots_of(off, None, None, |t| Ok(elected(t))).is_err());
        assert!(slots_of(BTreeMap::new(), None, None, |t| Ok(elected(t))).is_err());
    }
}
