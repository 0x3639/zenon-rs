//! How many streams peers may have open to us at once: the limits of go-libp2p's resource manager
//! that go-zenon-v1 runs with (`p2p/host/resource-manager/limit_defaults.go`,
//! `libp2p.SetDefaultServiceLimits`). A stream counts from the moment it is admitted until its
//! owner lets go of it.
//!
//! Only streams of remotes are counted. The limits on our own are out of our reach.

use std::collections::hash_map::RandomState;
use std::collections::HashMap;
use std::sync::Arc;

use zenon_common::sync::{lock_rank, Mutex};

use super::limits::Limit;
use super::noise::ModernPeerId;
use super::protocols::{IDENTIFY_PROTOCOL_ID, IDENTIFY_PUSH_PROTOCOL_ID, PING_PROTOCOL_ID};

/// What streams are counted by.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Scope {
    All,
    /// Streams that have not agreed on a protocol yet.
    Unnamed,
    Peer(ModernPeerId),
    Protocol(&'static str),
    ProtocolPeer(&'static str, ModernPeerId),
    /// Identify requests and pushes together, which are one service in go-libp2p.
    Identify,
    IdentifyPeer(ModernPeerId),
}

impl Scope {
    fn limit(&self) -> Limit {
        match self {
            Self::All => Limit::new(1024, 1024),
            Self::Unnamed => Limit::new(128, 128),
            Self::Peer(_) => Limit::new(256, 128),
            Self::Protocol(IDENTIFY_PROTOCOL_ID | IDENTIFY_PUSH_PROTOCOL_ID | PING_PROTOCOL_ID)
            | Self::Identify => Limit::new(64, 64),
            Self::Protocol(_) => Limit::new(512, 256),
            Self::ProtocolPeer(IDENTIFY_PROTOCOL_ID | IDENTIFY_PUSH_PROTOCOL_ID, _)
            | Self::IdentifyPeer(_) => Limit::new(16, 0),
            Self::ProtocolPeer(PING_PROTOCOL_ID, _) => Limit::new(2, 0),
            Self::ProtocolPeer(..) => Limit::new(64, 4),
        }
    }
}

type Counts = HashMap<Scope, usize, RandomState>;

pub(super) struct StreamLimiter {
    memory_mib: usize,
    open: Mutex<Counts>,
}

impl StreamLimiter {
    pub(super) fn new(memory_mib: usize) -> Arc<Self> {
        let open = HashMap::with_hasher(RandomState::new());
        Arc::new(Self {
            memory_mib,
            open: Mutex::with_rank(open, lock_rank::L5),
        })
    }

    /// Admits a stream that `peer` has opened, unless that is over a limit
    /// (`resourceManager.OpenStream`).
    pub(super) fn open(self: &Arc<Self>, peer: &ModernPeerId) -> Option<StreamPermit> {
        let mut permit = StreamPermit {
            limiter: Arc::clone(self),
            peer: peer.clone(),
            scopes: Vec::new(),
        };
        let scopes = [Scope::Peer(peer.clone()), Scope::Unnamed, Scope::All];
        permit.enter(scopes, |_| false).then_some(permit)
    }

    /// Streams `peer` has open, and streams of all peers without a protocol.
    #[cfg(test)]
    pub(super) fn open_by(&self, peer: &ModernPeerId) -> (usize, usize) {
        let open = self.open.lock();
        let count = |scope| open.get(&scope).copied().unwrap_or(0);
        (count(Scope::Peer(peer.clone())), count(Scope::Unnamed))
    }

    #[cfg(test)]
    pub(super) fn is_idle(&self) -> bool {
        self.open.lock().is_empty()
    }
}

/// The place of one stream, given back on drop.
pub(super) struct StreamPermit {
    limiter: Arc<StreamLimiter>,
    peer: ModernPeerId,
    /// Where the stream counts.
    scopes: Vec<Scope>,
}

/// Takes those of `scopes` that `which` names out of the counts and out of `scopes`.
fn forget(open: &mut Counts, scopes: &mut Vec<Scope>, which: fn(&Scope) -> bool) {
    scopes.retain(|scope| {
        let leaves = which(scope);
        if leaves {
            let streams = open.get_mut(scope).expect("counted by `enter`");
            *streams -= 1;
            if *streams == 0 {
                open.remove(scope);
            }
        }
        !leaves
    });
}

impl StreamPermit {
    /// The stream speaks `protocol` from now on (`StreamManagementScope.SetProtocol`). `false` if
    /// that is over a limit; the stream has to go then.
    #[must_use]
    pub(super) fn set_protocol(&mut self, protocol: &'static str) -> bool {
        let of_peer = Scope::ProtocolPeer(protocol, self.peer.clone());
        let named = [Scope::Protocol(protocol), of_peer];
        self.enter(named, |scope| *scope == Scope::Unnamed)
    }

    /// The stream is served as one of Identify's (`StreamManagementScope.SetService`). `false` if
    /// that is over a limit.
    #[must_use]
    pub(super) fn set_identify(&mut self) -> bool {
        let served = [Scope::Identify, Scope::IdentifyPeer(self.peer.clone())];
        self.enter(served, |_| false)
    }

    /// Counts the stream in all of `scopes` and no longer in those that `left` names. If one of
    /// `scopes` is full, nothing changes.
    fn enter<const N: usize>(&mut self, scopes: [Scope; N], left: fn(&Scope) -> bool) -> bool {
        let mut open = self.limiter.open.lock();
        let memory = self.limiter.memory_mib;
        let full = |s: &Scope| open.get(s).is_some_and(|n| *n >= s.limit().with(memory));
        if scopes.iter().any(full) {
            return false;
        }
        forget(&mut open, &mut self.scopes, left);
        for scope in scopes {
            *open.entry(scope.clone()).or_insert(0) += 1;
            self.scopes.push(scope);
        }
        true
    }
}

impl Drop for StreamPermit {
    fn drop(&mut self) {
        forget(&mut self.limiter.open.lock(), &mut self.scopes, |_| true);
    }
}

#[cfg(test)]
mod tests {
    use super::super::noise::ModernIdentity;
    use super::super::protocols::{ETH_PROTOCOL_ID, KAD_PROTOCOL_ID, TIE_BREAK_PROTOCOL_ID};
    use super::*;

    fn peer() -> ModernPeerId {
        ModernIdentity::generate_ed25519().unwrap().peer_id()
    }

    /// What go-libp2p does at once with the streams it has accepted.
    fn admit(
        limiter: &Arc<StreamLimiter>,
        peer: &ModernPeerId,
        protocol: Option<&'static str>,
    ) -> Result<StreamPermit, &'static str> {
        let mut permit = limiter.open(peer).ok_or("open")?;
        if let Some(protocol) = protocol {
            if !permit.set_protocol(protocol) {
                return Err("protocol");
            }
            let identify = [IDENTIFY_PROTOCOL_ID, IDENTIFY_PUSH_PROTOCOL_ID].contains(&protocol);
            if identify && !permit.set_identify() {
                return Err("service");
            }
        }
        Ok(permit)
    }

    /// How many streams get in, and what stops the next one.
    fn fill(
        limiter: &Arc<StreamLimiter>,
        held: &mut Vec<StreamPermit>,
        protocol: Option<&'static str>,
        mut peer: impl FnMut() -> ModernPeerId,
    ) -> (usize, &'static str) {
        let before = held.len();
        loop {
            match admit(limiter, &peer(), protocol) {
                Ok(permit) => held.push(permit),
                Err(step) => return (held.len() - before, step),
            }
        }
    }

    /// A stream that gets its protocol never counts as one with and one without at once, which
    /// could turn another one away.
    #[test]
    fn a_stream_counts_once_while_it_gets_its_protocol() {
        let limiter = StreamLimiter::new(2048);
        let done = std::sync::atomic::AtomicBool::new(false);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let peer = peer();
                for _ in 0..5_000 {
                    assert!(admit(&limiter, &peer, ETH).is_ok());
                }
                done.store(true, std::sync::atomic::Ordering::Release);
            });
            while !done.load(std::sync::atomic::Ordering::Acquire) {
                let open = limiter.open.lock();
                let count = |scope| open.get(&scope).copied().unwrap_or(0);
                let (unnamed, named) = (Scope::Unnamed, Scope::Protocol(ETH_PROTOCOL_ID));
                let counted = (count(unnamed), count(named), count(Scope::All));
                drop(open);
                assert!(
                    [(0, 0, 0), (1, 0, 1), (0, 1, 1)].contains(&counted),
                    "{counted:?}"
                );
            }
        });
    }

    const ETH: Option<&str> = Some(ETH_PROTOCOL_ID);
    const KAD: Option<&str> = Some(KAD_PROTOCOL_ID);
    const TIE: Option<&str> = Some(TIE_BREAK_PROTOCOL_ID);
    const ID: Option<&str> = Some(IDENTIFY_PROTOCOL_ID);
    const PUSH: Option<&str> = Some(IDENTIFY_PUSH_PROTOCOL_ID);
    const PING: Option<&str> = Some(PING_PROTOCOL_ID);

    /// How many streams go-libp2p v0.52.0's resource manager admits, printed by the real one with
    /// the options of go-zenon-v1, for machines with next to no memory, 4, 16 and 64 GiB.
    #[test]
    fn limits_match_go_libp2p() {
        for (memory, unnamed, [one, all], small, [rest, total]) in [
            (0, 128, [64, 512], 64, [46, 256]),
            (512, 192, [66, 640], 96, [104, 320]),
            (2048, 384, [72, 1024], 192, [278, 512]),
            (8192, 1152, [96, 2560], 576, [974, 1280]),
        ] {
            // One protocol at a time: all streams of one peer, then each of another.
            let alone = |protocol| {
                let one = peer();
                let limiter = StreamLimiter::new(memory);
                let of_one = fill(&limiter, &mut Vec::new(), protocol, || one.clone());
                assert!(limiter.is_idle());
                (of_one, fill(&limiter, &mut Vec::new(), protocol, peer))
            };
            for protocol in [ETH, KAD, TIE] {
                assert_eq!(alone(protocol), ((one, "protocol"), (all, "protocol")));
            }
            for protocol in [ID, PUSH] {
                assert_eq!(alone(protocol), ((16, "protocol"), (small, "protocol")));
            }
            assert_eq!(alone(PING), ((2, "protocol"), (small, "protocol")));
            assert_eq!(alone(None), ((unnamed, "open"), (unnamed, "open")));

            // One peer with everything it can get. Another peer is not affected.
            let limiter = StreamLimiter::new(memory);
            let mut held = Vec::new();
            let greedy = peer();
            let mut run = |protocol| fill(&limiter, &mut held, protocol, || greedy.clone());
            for protocol in [ETH, KAD, TIE] {
                assert_eq!(run(protocol), (one, "protocol"));
            }
            assert_eq!(run(ID), (16, "protocol"));
            assert_eq!(run(PING), (2, "protocol"));
            assert_eq!(run(None), (rest, "open"));
            assert_eq!(limiter.open_by(&greedy), (total, rest));
            for protocol in [PING, None] {
                assert!(admit(&limiter, &peer(), protocol).is_ok());
            }
            drop(held);
            assert!(limiter.is_idle());

            // Requests and pushes are one service.
            let mut held = Vec::new();
            for _ in 0..10 {
                held.push(admit(&limiter, &greedy, ID).ok().unwrap());
            }
            let pushes = fill(&limiter, &mut held, PUSH, || greedy.clone());
            assert_eq!(pushes, (6, "service"));
        }
    }

    /// All streams together, with every protocol in use, printed by the real one as well.
    #[test]
    fn all_streams_together_have_a_limit() {
        let small = StreamLimiter::new(0);
        let mut held = Vec::new();
        assert_eq!(fill(&small, &mut held, ETH, peer), (512, "protocol"));
        assert_eq!(fill(&small, &mut held, KAD, peer), (512, "open"));
        assert_eq!(fill(&small, &mut held, None, peer), (0, "open"));

        let large = StreamLimiter::new(8192);
        let mut held = Vec::new();
        for (protocol, got) in [
            (ETH, (2560, "protocol")),
            (KAD, (2560, "protocol")),
            (TIE, (2560, "protocol")),
            (ID, (576, "protocol")),
            (PUSH, (0, "service")),
            (PING, (576, "protocol")),
            (None, (384, "open")),
        ] {
            assert_eq!(fill(&large, &mut held, protocol, peer), got);
        }
    }

    /// A stream that is refused, or whose task panics or is cancelled, leaves nothing behind.
    #[tokio::test]
    async fn no_place_is_lost() {
        let limiter = StreamLimiter::new(0);
        let peer = peer();
        let held: Vec<_> = (0..2).map(|_| admit(&limiter, &peer, PING)).collect();
        for _ in 0..1000 {
            assert_eq!(admit(&limiter, &peer, PING).err(), Some("protocol"));
        }
        assert_eq!(limiter.open_by(&peer), (2, 0));

        let permit = limiter.open(&peer).unwrap();
        let panics = tokio::spawn(async move {
            let _permit = permit;
            panic!("the task of a stream");
        });
        assert!(panics.await.unwrap_err().is_panic());
        let permit = limiter.open(&peer).unwrap();
        let hangs = tokio::spawn(async move {
            let _permit = permit;
            std::future::pending::<()>().await;
        });
        tokio::task::yield_now().await;
        hangs.abort();
        assert!(hangs.await.unwrap_err().is_cancelled());
        assert_eq!(limiter.open_by(&peer), (2, 0));
        drop(held);
        assert!(limiter.is_idle());
    }
}
