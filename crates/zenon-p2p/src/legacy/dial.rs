//! Outbound dial scheduler and discovery task state machine (`p2p/legacy/dial.go`).

use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap};
use std::fmt;
use std::sync::Arc;
use std::time::{Duration, Instant};

use zenon_common::encoding::hex::encode_hex;
use zenon_common::rand::WyRand;

use super::peer::LegacyPeer;
use super::server::{ConnFlag, LegacyServer};
use crate::discover::{Node, NodeId, Table};

/// Duration to wait before redialing the same node.
pub const DIAL_HISTORY_EXPIRATION: Duration = Duration::from_secs(30);
/// Minimum interval between discovery lookups.
pub const LOOKUP_INTERVAL: Duration = Duration::from_secs(4);

#[derive(Clone, Debug)]
struct PastDial {
    id: NodeId,
    exp: Instant,
}

impl PartialEq for PastDial {
    fn eq(&self, other: &Self) -> bool {
        self.exp == other.exp && self.id == other.id
    }
}
impl Eq for PastDial {}

impl PartialOrd for PastDial {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Reversed ordering so `BinaryHeap` acts as a min-heap by `exp` (earliest first).
impl Ord for PastDial {
    fn cmp(&self, other: &Self) -> Ordering {
        other
            .exp
            .cmp(&self.exp)
            .then_with(|| other.id.cmp(&self.id))
    }
}

/// Min-heap remembering recent or active dials (`legacy.dialHistory`).
#[derive(Default)]
pub(crate) struct DialHistory {
    heap: BinaryHeap<PastDial>,
}

impl DialHistory {
    pub(crate) fn len(&self) -> usize {
        self.heap.len()
    }

    pub(crate) fn min_exp(&self) -> Option<Instant> {
        self.heap.peek().map(|p| p.exp)
    }

    pub(crate) fn add(&mut self, id: NodeId, exp: Instant) {
        self.heap.push(PastDial { id, exp });
    }

    pub(crate) fn remove(&mut self, id: NodeId) {
        let mut items: Vec<PastDial> = self.heap.drain().collect();
        if let Some(pos) = items.iter().position(|p| p.id == id) {
            items.swap_remove(pos);
        }
        self.heap = items.into_iter().collect();
    }

    pub(crate) fn contains(&self, id: NodeId) -> bool {
        self.heap.iter().any(|p| p.id == id)
    }

    pub(crate) fn expire(&mut self, now: Instant) {
        while let Some(top) = self.heap.peek() {
            if top.exp < now {
                self.heap.pop();
            } else {
                break;
            }
        }
    }
}

/// Scheduled dial/discovery task executed by `LegacyServer::run`.
#[derive(Clone, Debug)]
pub(crate) enum DialTask {
    Dial {
        id: u64,
        flags: ConnFlag,
        dest: Node,
    },
    Discover {
        id: u64,
        bootstrap: bool,
    },
    WaitExpire {
        id: u64,
        duration: Duration,
    },
}

impl DialTask {
    pub(crate) fn task_id(&self) -> u64 {
        match self {
            Self::Dial { id, .. } | Self::Discover { id, .. } | Self::WaitExpire { id, .. } => *id,
        }
    }

    pub(crate) async fn execute(self, srv: Arc<LegacyServer>) -> CompletedTask {
        match self {
            Self::Dial { id, flags, dest } => {
                srv.dial_node(flags, dest.clone()).await;
                CompletedTask::Dial { id, dest }
            }
            Self::Discover { id, bootstrap } => {
                let results = srv.run_discover_task(bootstrap).await;
                CompletedTask::Discover {
                    id,
                    bootstrap,
                    results,
                }
            }
            Self::WaitExpire { id, duration } => {
                tokio::select! {
                    _ = tokio::time::sleep(duration) => {}
                    _ = srv.quit_cancelled() => {}
                }
                CompletedTask::WaitExpire { id }
            }
        }
    }
}

impl fmt::Display for DialTask {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Dial { flags, dest, .. } => {
                write!(
                    f,
                    "{flags} {} {}:{}",
                    encode_hex(&dest.id.0[..8]),
                    dest.ip,
                    dest.tcp
                )
            }
            Self::Discover { bootstrap, .. } => {
                if *bootstrap {
                    f.write_str("discovery bootstrap")
                } else {
                    f.write_str("discovery lookup")
                }
            }
            Self::WaitExpire { duration, .. } => {
                write!(f, "wait for dial hist expire ({duration:?})")
            }
        }
    }
}

pub(crate) enum CompletedTask {
    Dial {
        id: u64,
        dest: Node,
    },
    Discover {
        id: u64,
        bootstrap: bool,
        results: Vec<Node>,
    },
    WaitExpire {
        id: u64,
    },
}

impl CompletedTask {
    pub(crate) fn task_id(&self) -> u64 {
        match self {
            Self::Dial { id, .. } | Self::Discover { id, .. } | Self::WaitExpire { id } => *id,
        }
    }
}

/// Schedules outbound dials and discovery lookups (`legacy.dialstate`).
pub(crate) struct DialState {
    max_dyn_dials: usize,
    ntab: Option<Arc<Table>>,
    lookup_running: bool,
    bootstrapped: bool,
    lookup_buf: Vec<Node>,
    static_nodes: HashMap<NodeId, Node>,
    hist: DialHistory,
    dialing: DialHistory,
    next_task_id: u64,
}

impl DialState {
    pub(crate) fn new(
        static_nodes: &[Node],
        ntab: Option<Arc<Table>>,
        max_dyn_dials: usize,
    ) -> Self {
        let mut s_map = HashMap::new();
        for n in static_nodes {
            s_map.insert(n.id, n.clone());
        }
        Self {
            max_dyn_dials,
            ntab,
            lookup_running: false,
            bootstrapped: false,
            lookup_buf: Vec::new(),
            static_nodes: s_map,
            hist: DialHistory::default(),
            dialing: DialHistory::default(),
            next_task_id: 1,
        }
    }

    fn alloc_id(&mut self) -> u64 {
        let id = self.next_task_id;
        self.next_task_id = self.next_task_id.wrapping_add(1);
        id
    }

    pub(crate) fn add_static(&mut self, n: Node) {
        self.static_nodes.insert(n.id, n);
    }

    pub(crate) fn new_tasks(
        &mut self,
        n_running: usize,
        peers: &HashMap<NodeId, Arc<LegacyPeer>>,
        now: Instant,
    ) -> Vec<DialTask> {
        let mut newtasks = Vec::new();

        // Compute number of dynamic dials needed.
        let mut need_dyn_dials = self.max_dyn_dials as isize;
        for p in peers.values() {
            if p.is_flag(ConnFlag::DYN_DIALED) {
                need_dyn_dials -= 1;
            }
        }
        need_dyn_dials -= self.dialing.len() as isize;

        self.hist.expire(now);
        self.dialing.expire(now);

        let mut try_add_dial = |dialing: &mut DialHistory,
                                hist: &DialHistory,
                                next_id: &mut u64,
                                flags: ConnFlag,
                                n: Node|
         -> bool {
            if dialing.contains(n.id) || peers.contains_key(&n.id) || hist.contains(n.id) {
                return false;
            }
            dialing.add(n.id, now + DIAL_HISTORY_EXPIRATION * 10);
            let id = *next_id;
            *next_id = next_id.wrapping_add(1);
            newtasks.push(DialTask::Dial { id, flags, dest: n });
            true
        };

        // Create dials for static nodes.
        let statics: Vec<Node> = self.static_nodes.values().cloned().collect();
        for n in statics {
            try_add_dial(
                &mut self.dialing,
                &self.hist,
                &mut self.next_task_id,
                ConnFlag::STATIC_DIALED,
                n,
            );
        }

        // Random nodes from table for half of dynamic dials.
        let random_candidates = (need_dyn_dials / 2).max(0) as usize;
        if random_candidates > 0 && self.bootstrapped {
            if let Some(ref tab) = self.ntab {
                let random_nodes = tab.read_random_nodes(self.max_dyn_dials / 2);
                for n in random_nodes.into_iter().take(random_candidates) {
                    if try_add_dial(
                        &mut self.dialing,
                        &self.hist,
                        &mut self.next_task_id,
                        ConnFlag::DYN_DIALED,
                        n,
                    ) {
                        need_dyn_dials -= 1;
                    }
                }
            }
        }

        // Dynamic dials from lookup buffer.
        let mut consumed = 0usize;
        for n in &self.lookup_buf {
            if need_dyn_dials <= 0 {
                break;
            }
            consumed += 1;
            if try_add_dial(
                &mut self.dialing,
                &self.hist,
                &mut self.next_task_id,
                ConnFlag::DYN_DIALED,
                n.clone(),
            ) {
                need_dyn_dials -= 1;
            }
        }
        if consumed > 0 {
            self.lookup_buf.drain(..consumed);
        }

        // Launch discovery lookup if more candidates needed.
        if need_dyn_dials > 0
            && (self.lookup_buf.len() as isize) < need_dyn_dials
            && !self.lookup_running
            && self.ntab.is_some()
        {
            self.lookup_running = true;
            let id = self.alloc_id();
            newtasks.push(DialTask::Discover {
                id,
                bootstrap: !self.bootstrapped,
            });
        }

        // Keep loop ticking when dial history entries are waiting to expire.
        if n_running == 0 && newtasks.is_empty() {
            if let Some(min_exp) = self.hist.min_exp() {
                let dur = min_exp.saturating_duration_since(now);
                let id = self.alloc_id();
                newtasks.push(DialTask::WaitExpire { id, duration: dur });
            }
        }

        newtasks
    }

    pub(crate) fn task_done(&mut self, task: CompletedTask, now: Instant) {
        match task {
            CompletedTask::Dial { dest, .. } => {
                self.hist.add(dest.id, now + DIAL_HISTORY_EXPIRATION);
                self.dialing.remove(dest.id);
            }
            CompletedTask::Discover {
                bootstrap, results, ..
            } => {
                if bootstrap {
                    self.bootstrapped = true;
                }
                self.lookup_running = false;
                self.lookup_buf.extend(results);
            }
            CompletedTask::WaitExpire { .. } => {}
        }
    }
}

pub(crate) fn random_node_id() -> NodeId {
    let mut raw = [0u8; 64];
    WyRand::from_entropy().fill_bytes(&mut raw);
    NodeId(raw)
}
