//! Why connections end, and what the other side is told (go-zenon-v1 `setupConn` and
//! `legacyPeer`).

use zenon_common::rlp;

use super::*;
use crate::legacy::peer::{BASE_PROTOCOL_LENGTH, HANDSHAKE_MSG};
use crate::message::RlpEncode;
use crate::peer_error::encode_disc_reason;

/// A client past the encryption handshake, with a second handle on its socket.
struct Raw {
    conn: Client,
    socket: std::net::TcpStream,
}

/// How the server ended a connection: the reasons it sent, usually one.
type Farewell = Vec<u64>;

impl Raw {
    async fn dial(srv: &LegacyServer, key: &SigningKey) -> Self {
        let addr = srv.listen_addr().unwrap();
        let stream = TcpStream::connect(addr).await.unwrap().into_std().unwrap();
        let socket = stream.try_clone().unwrap();
        let conn = new_rlpx_tcp(TcpStream::from_std(stream).unwrap());
        let node = Node::new(srv.self_node().id, addr.ip(), 0, addr.port());
        conn.do_enc_handshake(key, Some(&node)).await.unwrap();
        Self { conn, socket }
    }

    async fn send(&self, code: u64, payload: &[u8]) {
        let msg = Msg::from_bytes(code, payload.to_vec());
        self.conn.write_msg(msg).await.unwrap();
    }

    /// Reads until the server closes the connection. Returns the reasons and the other messages.
    async fn drain(&self, name: &str) -> (Farewell, Vec<u64>) {
        let (mut reasons, mut others) = (Vec::new(), Vec::new());
        let read = async {
            while let Ok(mut msg) = self.conn.read_msg().await {
                match msg.code {
                    DISC_MSG => {
                        let payload = msg.read_all();
                        reasons.push(decode_disc_reason(&payload).unwrap().as_u64());
                    }
                    code => others.push(code),
                }
            }
        };
        let closed = timeout(TEST_TIMEOUT, read).await;
        assert!(closed.is_ok(), "{name}: still connected");
        (reasons, others)
    }
}

/// A server whose only protocol is `tst/1` with 2 codes. It returns what `answer` makes of the
/// first code it receives.
async fn server(answer: fn(u64) -> Result<(), P2pError>) -> (Arc<LegacyServer>, SigningKey) {
    let key = generate_key();
    let proto = Protocol {
        name: "tst".into(),
        version: 1,
        length: 2,
        run: Arc::new(move |_, rw| Box::pin(async move { answer(rw.read_msg().await?.code) })),
    };
    let srv = started(LegacyServerConfig {
        private_key: Some(key.clone()),
        protocols: vec![proto],
        ..config()
    })
    .await;
    (srv, key)
}

fn hello(id: &SigningKey) -> ProtoHandshake {
    make_proto_handshake(id, BASE_PROTOCOL_VERSION, "raw", vec![Cap::new("tst", 1)])
}

fn encoded(hello: &ProtoHandshake) -> Vec<u8> {
    let mut out = Vec::new();
    hello.rlp_encode(&mut out);
    out
}

/// The hello with `extra` bytes after its last field.
fn extended(hello: &ProtoHandshake, extra: &[u8]) -> Vec<u8> {
    let encoded = encoded(hello);
    let mut body = rlp::decode_list_payload(&mut &encoded[..])
        .unwrap()
        .to_vec();
    body.extend_from_slice(extra);
    let mut out = Vec::new();
    rlp::encode_list_header(body.len(), &mut out);
    out.extend_from_slice(&body);
    out
}

/// Our own hello always comes first, then at most the reason.
#[tokio::test]
async fn an_unacceptable_hello_is_answered_with_the_reason() {
    let (srv, srv_key) = server(|_| Ok(())).await;
    let key = generate_key();
    let good = hello(&key);
    let other = hello(&generate_key());
    let version = |version, h: &ProtoHandshake| {
        encoded(&ProtoHandshake {
            version,
            ..h.clone()
        })
    };
    let caps = |caps, h: &ProtoHandshake| encoded(&ProtoHandshake { caps, ..h.clone() });
    let id = |id| encoded(&ProtoHandshake { id, ..good.clone() });
    let own = encoded(&hello(&srv_key));
    let mut trailing = encoded(&good);
    trailing.push(0);
    let mut off_curve = good.id;
    off_curve.0[63] ^= 1;

    let cases: Vec<(&str, u64, Vec<u8>, &SigningKey, Farewell)> = vec![
        (
            "another version",
            HANDSHAKE_MSG,
            version(5, &good),
            &key,
            vec![6],
        ),
        (
            "that comes first",
            HANDSHAKE_MSG,
            version(3, &other),
            &key,
            vec![6],
        ),
        (
            "another identity",
            HANDSHAKE_MSG,
            encoded(&other),
            &key,
            vec![9],
        ),
        (
            "then that",
            HANDSHAKE_MSG,
            caps(vec![], &other),
            &key,
            vec![9],
        ),
        ("ourselves", HANDSHAKE_MSG, own, &srv_key, vec![10]),
        (
            "no protocol",
            HANDSHAKE_MSG,
            caps(vec![], &good),
            &key,
            vec![3],
        ),
        (
            "another one",
            HANDSHAKE_MSG,
            caps(vec![Cap::new("tst", 2)], &good),
            &key,
            vec![3],
        ),
        (
            "no identity",
            HANDSHAKE_MSG,
            id(NodeId::ZERO),
            &key,
            vec![2],
        ),
        ("no public key", HANDSHAKE_MSG, id(off_curve), &key, vec![2]),
        ("no list", HANDSHAKE_MSG, vec![0x04], &key, vec![2]),
        ("empty", HANDSHAKE_MSG, vec![], &key, vec![2]),
        ("trailing bytes", HANDSHAKE_MSG, trailing, &key, vec![2]),
        (
            "cut extra field",
            HANDSHAKE_MSG,
            extended(&good, &[0x82, 1]),
            &key,
            vec![2],
        ),
        ("another message", PING_MSG, vec![0xc0], &key, vec![2]),
        (
            "a hello under another code",
            BASE_PROTOCOL_LENGTH,
            encoded(&good),
            &key,
            vec![2],
        ),
        // A peer that leaves is not told anything.
        (
            "disconnect",
            DISC_MSG,
            encode_disc_reason(DiscReason(4)),
            &key,
            vec![],
        ),
        ("bad disconnect", DISC_MSG, vec![], &key, vec![]),
    ];
    let (mut got, mut want) = (Vec::new(), Vec::new());
    for (name, code, payload, id, farewell) in cases {
        let client = Raw::dial(&srv, id).await;
        client.send(code, &payload).await;
        let (reasons, others) = client.drain(name).await;
        assert_eq!(others, [HANDSHAKE_MSG], "{name}");
        got.push((name, reasons));
        want.push((name, farewell));
    }
    assert_eq!(got, want);
    assert_eq!(srv.peer_count(), 0);
    srv.stop_server().await;
}

/// Fields that a later version may add are ignored.
#[tokio::test]
async fn a_hello_may_have_more_fields() {
    let (srv, _) = server(|_| Ok(())).await;
    let key = generate_key();
    let client = Raw::dial(&srv, &key).await;
    // A number, a string and a list, whose content nobody looks at.
    let extra = [0x07, 0x82, 0xab, 0xcd, 0xc2, 0x81, 0x01];
    let hello = extended(&hello(&key), &extra);
    client.send(HANDSHAKE_MSG, &hello).await;
    wait_until("peer admitted", || srv.peer_count() == 1).await;
    srv.stop_server().await;
    let ended = client.drain("server stopped").await;
    assert_eq!(ended, (vec![8], vec![HANDSHAKE_MSG]));
}

/// What a peer does wrong, and what becomes of the result of a protocol.
#[tokio::test]
async fn a_session_ends_with_the_reason() {
    let (srv, _) = server(|code| match code {
        0 => Ok(()),
        _ => Err(P2pError::other("failed")),
    })
    .await;
    let cases = [
        ("the socket closed", None, vec![1]),
        ("another hello", Some((HANDSHAKE_MSG, vec![0xc0])), vec![2]),
        ("base code 4", Some((4, vec![0xc0])), vec![2]),
        ("base code 15", Some((15, vec![0xc0])), vec![2]),
        (
            "no protocol's code",
            Some((BASE_PROTOCOL_LENGTH + 2, vec![])),
            vec![2],
        ),
        (
            "protocol done",
            Some((BASE_PROTOCOL_LENGTH, vec![])),
            vec![0],
        ),
        (
            "protocol failed",
            Some((BASE_PROTOCOL_LENGTH + 1, vec![])),
            vec![12],
        ),
        ("disconnect", Some((DISC_MSG, vec![0xc1, 0x04])), vec![]),
        ("bad disconnect", Some((DISC_MSG, vec![0xc1])), vec![]),
    ];
    let (mut got, mut want) = (Vec::new(), Vec::new());
    for (name, message, farewell) in cases {
        let key = generate_key();
        let client = Raw::dial(&srv, &key).await;
        client.send(HANDSHAKE_MSG, &encoded(&hello(&key))).await;
        wait_until("peer admitted", || srv.peer_count() == 1).await;
        // These do not end it.
        client.send(PONG_MSG, &[0xc0]).await;
        client.send(PING_MSG, &[0xc0]).await;
        match message {
            Some((code, payload)) => client.send(code, &payload).await,
            None => client.socket.shutdown(std::net::Shutdown::Write).unwrap(),
        }
        let (reasons, _) = client.drain(name).await;
        got.push((name, reasons));
        want.push((name, farewell));
        wait_until("peer removed", || srv.peer_count() == 0).await;
    }
    assert_eq!(got, want);
    srv.stop_server().await;
}
