//! How many connections one IP may hold on the WebSocket port, from when they are accepted until
//! they are closed (go-zenon-v1 `internal/rpc/ws_iplimit.go`).

use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{copy, sink, AsyncReadExt as _, AsyncWriteExt as _};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use zenon_common::sync::Mutex;

use crate::rpc::transport::Io;

/// How long a refused connection is kept to take the reply (`wsPerIPRefusalBudget`).
const REFUSAL_BUDGET: Duration = Duration::from_secs(1);
/// How much is read from it meanwhile (`wsPerIPRefusalDrainBytes`).
const REFUSAL_DRAIN_BYTES: u64 = 64 << 10;
/// How many refused connections are kept at once (`maxPendingWSPerIPRefusals`).
const MAX_PENDING_REFUSALS: usize = 64;
/// How many slots a refused connection has to leave free besides its own, so that refusals never
/// take what others need (`wsRefusalFreeSlots`).
const REFUSAL_FREE_SLOTS: usize = 1;
/// `wsPerIPRefusalResponse`.
const REFUSAL: &[u8] = b"HTTP/1.1 429 Too Many Requests\r\n\
    Content-Type: text/plain; charset=utf-8\r\n\
    X-Content-Type-Options: nosniff\r\n\
    Connection: close\r\n\
    Content-Length: 44\r\n\
    \r\n\
    too many websocket connections from this IP\n";

/// What counts as one IP (`wsPeerIP`): the same IPv4 address in both of its forms, and an IPv6
/// address together with the link that it is on.
type Peer = (IpAddr, u32);

fn peer_of(addr: SocketAddr) -> Peer {
    let link = match addr {
        SocketAddr::V4(_) => 0,
        SocketAddr::V6(addr) => addr.scope_id(),
    };
    (addr.ip().to_canonical(), link)
}

#[derive(Debug, Default)]
struct Peers {
    admitted: HashMap<Peer, usize>,
    /// Those that are being told so, one connection each (`maxWSPerIPRefusalsPerIP`).
    refused: HashSet<Peer>,
}

/// Counts the connections of each IP.
#[derive(Debug)]
pub(crate) struct IpLimit {
    max_per_ip: usize,
    peers: Mutex<Peers>,
}

/// What becomes of an accepted connection.
#[derive(Debug)]
pub(crate) enum Verdict {
    /// It is served, and holds this until it is closed.
    Admitted(AdmittedPeer),
    /// It is told why it is not.
    Refused(RefusedPeer),
    /// It is closed without a word.
    Closed,
}

/// A connection that counts for its IP.
#[derive(Debug)]
pub(crate) struct AdmittedPeer {
    limit: Arc<IpLimit>,
    peer: Peer,
}

/// A connection over the limit, with a slot to answer it.
#[derive(Debug)]
pub(crate) struct RefusedPeer {
    limit: Arc<IpLimit>,
    peer: Peer,
    _slot: OwnedSemaphorePermit,
}

impl IpLimit {
    pub fn new(max_per_ip: usize) -> Arc<Self> {
        Arc::new(Self {
            max_per_ip,
            peers: Mutex::default(),
        })
    }

    /// Decides on a connection from `addr`, for which the caller holds one of the `slots` that
    /// there are for all connections. If it is not admitted, that slot is free for the next one.
    pub fn judge(self: &Arc<Self>, addr: SocketAddr, slots: &Arc<Semaphore>) -> Verdict {
        let peer = peer_of(addr);
        let limit = Arc::clone(self);
        let mut peers = self.peers.lock();
        let admitted = peers.admitted.get(&peer).copied().unwrap_or_default();
        if admitted < self.max_per_ip {
            peers.admitted.insert(peer, admitted + 1);
            return Verdict::Admitted(AdmittedPeer { limit, peer });
        }
        if peers.refused.len() >= MAX_PENDING_REFUSALS || peers.refused.contains(&peer) {
            return Verdict::Closed;
        }
        let slot = Arc::clone(slots).try_acquire_owned();
        // Only the caller takes slots, so there will not be fewer.
        match slot {
            Ok(slot) if slots.available_permits() >= REFUSAL_FREE_SLOTS => {
                peers.refused.insert(peer);
                Verdict::Refused(RefusedPeer {
                    limit,
                    peer,
                    _slot: slot,
                })
            }
            _ => Verdict::Closed,
        }
    }
}

impl Drop for AdmittedPeer {
    fn drop(&mut self) {
        let mut peers = self.limit.peers.lock();
        match peers.admitted.get_mut(&self.peer) {
            Some(count) if *count > 1 => *count -= 1,
            _ => drop(peers.admitted.remove(&self.peer)),
        }
    }
}

impl Drop for RefusedPeer {
    fn drop(&mut self) {
        self.limit.peers.lock().refused.remove(&self.peer);
    }
}

impl RefusedPeer {
    /// Tells the client why, and closes the connection when the client has or the time is up.
    pub async fn answer(self, mut io: impl Io) {
        let told = async {
            io.write_all(REFUSAL).await?;
            let _ = io.shutdown().await;
            // Closing with something unread resets the connection, and the client may lose the
            // reply.
            copy(&mut (&mut io).take(REFUSAL_DRAIN_BYTES), &mut sink()).await
        };
        let _ = tokio::time::timeout(REFUSAL_BUDGET, told).await;
        // Before the slot.
        drop(io);
    }
}

#[cfg(test)]
mod tests {
    use std::net::{Ipv4Addr, SocketAddrV6};

    use tokio::io::{duplex, DuplexStream};
    use tokio::time::Instant;

    use super::*;

    fn addr(ip: &str) -> SocketAddr {
        SocketAddr::new(ip.parse().unwrap(), 40000)
    }

    fn nth(n: usize) -> SocketAddr {
        (Ipv4Addr::new(10, 0, 0, n as u8), 40000).into()
    }

    fn admitted(verdict: Verdict) -> AdmittedPeer {
        match verdict {
            Verdict::Admitted(peer) => peer,
            other => panic!("{other:?}"),
        }
    }

    fn refused(verdict: Verdict) -> RefusedPeer {
        match verdict {
            Verdict::Refused(peer) => peer,
            other => panic!("{other:?}"),
        }
    }

    fn closed(verdict: Verdict) {
        assert!(matches!(verdict, Verdict::Closed), "{verdict:?}");
    }

    /// The IPs that hold something.
    fn known(limit: &IpLimit) -> (usize, usize) {
        let peers = limit.peers.lock();
        (peers.admitted.len(), peers.refused.len())
    }

    /// go-zenon-v1 `TestWSPeerIPNormalization`.
    #[test]
    fn an_ip_has_one_count_in_all_of_its_forms() {
        let on_link = |link| SocketAddrV6::new("fe80::1".parse().unwrap(), 1, 0, link).into();
        let mapped = addr("::ffff:192.0.2.1");
        assert_eq!(peer_of(mapped), peer_of(addr("192.0.2.1")));
        let port = SocketAddr::new(mapped.ip(), 1);
        assert_eq!(peer_of(mapped), peer_of(port));
        assert_ne!(peer_of(on_link(1)), peer_of(on_link(2)));
        assert_ne!(peer_of(addr("::1")), peer_of(addr("127.0.0.1")));

        let slots = Arc::new(Semaphore::new(8));
        let limit = IpLimit::new(1);
        let first = admitted(limit.judge(mapped, &slots));
        drop(refused(limit.judge(addr("192.0.2.1"), &slots)));
        drop(first);
        assert_eq!(known(&limit), (0, 0));
        drop(admitted(limit.judge(addr("192.0.2.1"), &slots)));
    }

    /// go-zenon-v1 `TestWSPerIPSlotReleasedExactlyOnce`.
    #[test]
    fn a_connection_gives_back_one_slot() {
        let slots = Arc::new(Semaphore::new(8));
        let limit = IpLimit::new(3);
        let judge = || limit.judge(nth(0), &slots);
        let mut held: Vec<_> = (0..3).map(|_| admitted(judge())).collect();
        drop(refused(judge()));
        held.pop();
        held.push(admitted(judge()));
        drop(refused(judge()));
        held.truncate(1);
        held.push(admitted(judge()));
        held.push(admitted(judge()));
        drop(refused(judge()));
        held.clear();
        assert_eq!(known(&limit), (0, 0));
    }

    /// go-zenon-v1 `TestWSPerIPRefusalNeverBlocksAccept`: one at a time is told for each IP, and 64
    /// for all of them. The rest are closed at once.
    #[test]
    fn few_are_told_that_they_are_refused() {
        let slots = Arc::new(Semaphore::new(1000));
        let limit = IpLimit::new(1);
        let judge = |n| limit.judge(nth(n), &slots);
        let _held: Vec<_> = (0..66).map(|n| admitted(judge(n))).collect();

        let mut told = vec![refused(judge(0))];
        closed(judge(0));
        told.extend((1..64).map(|n| refused(judge(n))));
        closed(judge(64));
        assert_eq!(slots.available_permits(), 1000 - 64);

        // One that is done makes room for one, of its own IP or of another.
        drop(told.swap_remove(0));
        told.push(refused(judge(0)));
        closed(judge(64));
        told.pop();
        told.push(refused(judge(64)));
        closed(judge(65));
        told.clear();
        assert_eq!(known(&limit), (66, 0));
        assert_eq!(slots.available_permits(), 1000);
    }

    /// go-zenon-v1 `TestWSPerIPRefusalsChargeGlobalSlots`.
    #[test]
    fn a_refusal_leaves_a_slot_for_others() {
        let limit = IpLimit::new(1);
        // Besides the slot of the connection that is judged.
        let slots = Arc::new(Semaphore::new(2));
        let _held = [
            admitted(limit.judge(nth(0), &slots)),
            admitted(limit.judge(nth(1), &slots)),
        ];
        let told = refused(limit.judge(nth(0), &slots));
        assert_eq!(slots.available_permits(), 1);
        closed(limit.judge(nth(1), &slots));
        assert_eq!(slots.available_permits(), 1);
        drop(told);
        assert_eq!(slots.available_permits(), 2);
        drop(refused(limit.judge(nth(1), &slots)));
    }

    /// Answers a refused connection whose transport holds `room` bytes in each direction, and
    /// gives the client's end.
    fn answering(
        room: usize,
    ) -> (
        DuplexStream,
        Arc<IpLimit>,
        impl std::future::Future<Output = ()>,
    ) {
        let slots = Arc::new(Semaphore::new(8));
        let limit = IpLimit::new(0);
        let peer = refused(limit.judge(nth(0), &slots));
        let (client, server) = duplex(room);
        (client, limit, peer.answer(server))
    }

    /// go-zenon-v1 `TestWSPerIPRefusalEndsAtBudget`: neither one that does not read nor one that
    /// stays after it has read is kept for longer.
    #[tokio::test(start_paused = true)]
    async fn a_refusal_ends_when_its_time_is_up() {
        for room in [10, 1000] {
            let (mut client, limit, answer) = answering(room);
            let started = Instant::now();
            answer.await;
            assert_eq!(started.elapsed().as_secs(), 1, "{room}");
            assert_eq!(known(&limit), (0, 0));
            let mut got = Vec::new();
            client.read_to_end(&mut got).await.unwrap();
            assert_eq!(got, &REFUSAL[..room.min(REFUSAL.len())]);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_refusal_ends_when_the_client_has_gone() {
        let (mut client, limit, answer) = answering(1000);
        let started = Instant::now();
        let reads = async move {
            let mut got = Vec::new();
            client.read_to_end(&mut got).await.unwrap();
            assert_eq!(got, REFUSAL);
        };
        tokio::join!(answer, reads);
        assert_eq!(started.elapsed(), Duration::ZERO);
        assert_eq!(known(&limit), (0, 0));
    }

    /// What a client sends is read, so that it gets the reply, but only so much of it.
    #[tokio::test(start_paused = true)]
    async fn a_refused_client_is_read_for_so_long() {
        let (mut client, _, answer) = answering(1000);
        let started = Instant::now();
        let sends = async move {
            let mut sent = 0;
            while sent < 10 * REFUSAL_DRAIN_BYTES as usize {
                let Ok(n) = client.write(&[b'x'; 1000]).await else {
                    break;
                };
                sent += n;
            }
            sent
        };
        let ((), sent) = tokio::join!(answer, sends);
        assert_eq!(started.elapsed(), Duration::ZERO);
        // The last of it was still on its way.
        let read = REFUSAL_DRAIN_BYTES as usize;
        assert!((read..=read + 1000).contains(&sent), "{sent}");
    }
}
