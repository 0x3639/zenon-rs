package main

import (
	"bytes"
	"encoding/json"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
)

const p2pResultMarker = "GO_ORACLE_P2P_RESULT:"

// p2pHelperRunner is registered by init() in p2p_helper.go when built with
// `-tags p2p_oracle_overlay`.
var p2pHelperRunner func() *P2PVectors

type P2PVectors struct {
	Meta              VectorMeta             `json:"meta"`
	DiscV4Packets     []DiscV4PacketVector   `json:"discv4_packets"`
	ProtoHandshakes   []ProtoHandshakeVector `json:"proto_handshakes"`
	DiscReasons       []DiscReasonVector     `json:"disc_reasons"`
	DiscReasonDecodes []DiscReasonDecodeCase `json:"disc_reason_decode_cases"`
	NodeRLPCases      []NodeRLPVector        `json:"node_rlp_cases"`
	NodeDBKeys        []NodeDBKeyVector      `json:"nodedb_keys"`
	NodeDBVarints     []NodeDBVarintVector   `json:"nodedb_varints"`
	NodeIDPeerIDPairs []NodeIDPeerIDVector   `json:"node_id_peer_id_pairs"`
	RLPxTranscript    RLPxTranscriptVector   `json:"rlpx_transcript"`
	Libp2pWire        Libp2pWireVectors      `json:"libp2p_wire"`
}

// Libp2pWireVectors pins the post-Libp2pSpork wire encodings produced by the real go-libp2p /
// go-libp2p-kad-dht code go-zenon links (P2P-A golden vectors once rust-libp2p is evicted).
type Libp2pWireVectors struct {
	NoisePayloads []NoisePayloadVector `json:"noise_payloads"`
	KadMessages   []KadMessageVector   `json:"kad_messages"`
	Identify      IdentifyVector       `json:"identify"`
}

// NoisePayloadVector is a libp2p Noise `NoiseHandshakePayload` (identity key + go-libp2p
// `PrivKey.Sign` over `"noise-libp2p-static-key:" || static X25519 key`) for a fixed identity;
// the generator proves it by completing a real go-libp2p Noise XX handshake with it.
type NoisePayloadVector struct {
	Name           string `json:"name"`
	KeyType        string `json:"key_type"`
	PrivateKeyHex  string `json:"private_key_hex"`
	PublicKeyPBHex string `json:"public_key_pb_hex"`
	PeerID         string `json:"peer_id"`
	StaticPubHex   string `json:"static_x25519_pub_hex"`
	PayloadPBHex   string `json:"payload_pb_hex"`
	IdentitySigHex string `json:"identity_sig_hex"`
}

type KadPeerVector struct {
	PeerID     string   `json:"peer_id"`
	AddrsHex   []string `json:"addrs_hex"`
	Connection int32    `json:"connection"`
}

// KadMessageVector is a go-libp2p-kad-dht `pb.Message` marshalled by the real library.
type KadMessageVector struct {
	Name        string          `json:"name"`
	MsgType     int32           `json:"msg_type"`
	KeyHex      string          `json:"key_hex"`
	CloserPeers []KadPeerVector `json:"closer_peers"`
	PBHex       string          `json:"pb_hex"`
}

// IdentifyVector is a go-libp2p identify `pb.Identify` marshalled by the real library.
type IdentifyVector struct {
	ProtocolVersion string   `json:"protocol_version"`
	AgentVersion    string   `json:"agent_version"`
	PublicKeyPBHex  string   `json:"public_key_pb_hex"`
	ListenAddrsHex  []string `json:"listen_addrs_hex"`
	ObservedAddrHex string   `json:"observed_addr_hex"`
	Protocols       []string `json:"protocols"`
	PBHex           string   `json:"pb_hex"`
}

type DiscV4EndpointVector struct {
	IPHex string `json:"ip_hex"`
	IPStr string `json:"ip_str"`
	UDP   uint16 `json:"udp"`
	TCP   uint16 `json:"tcp"`
}

type DiscV4NodeVector struct {
	IPHex     string `json:"ip_hex"`
	IPStr     string `json:"ip_str"`
	UDP       uint16 `json:"udp"`
	TCP       uint16 `json:"tcp"`
	NodeIDHex string `json:"node_id_hex"`
}

type DiscV4PacketVector struct {
	Name               string                `json:"name"`
	PacketType         uint8                 `json:"packet_type"`
	PacketKind         string                `json:"packet_kind"`
	SignerPrivKeyHex   string                `json:"signer_privkey_hex"`
	SignerNodeIDHex    string                `json:"signer_node_id_hex"`
	RawPacketHex       string                `json:"raw_packet_hex"`
	MACHex             string                `json:"mac_hex"`
	SigHex             string                `json:"sig_hex"`
	RLPPayloadHex      string                `json:"rlp_payload_hex"`
	RecoveredNodeIDHex string                `json:"recovered_node_id_hex"`
	DecodedMACHex      string                `json:"decoded_mac_hex"`
	Version            *uint                 `json:"version,omitempty"`
	From               *DiscV4EndpointVector `json:"from,omitempty"`
	To                 *DiscV4EndpointVector `json:"to,omitempty"`
	ReplyTokHex        string                `json:"reply_tok_hex,omitempty"`
	TargetHex          string                `json:"target_hex,omitempty"`
	Nodes              []DiscV4NodeVector    `json:"nodes"`
	Expiration         uint64                `json:"expiration"`
}

type P2PCapVector struct {
	Name    string `json:"name"`
	Version uint   `json:"version"`
}

type ProtoHandshakeVector struct {
	Name       string         `json:"name"`
	Version    uint64         `json:"version"`
	ClientName string         `json:"client_name"`
	Caps       []P2PCapVector `json:"caps"`
	ListenPort uint64         `json:"listen_port"`
	IDHex      string         `json:"id_hex"`
	RLPHex     string         `json:"rlp_hex"`
}

type DiscReasonVector struct {
	Code   uint   `json:"code"`
	Name   string `json:"name"`
	RLPHex string `json:"rlp_hex"`
}

type DiscReasonDecodeCase struct {
	Name               string  `json:"name"`
	InputHex           string  `json:"input_hex"`
	DecodeBytesReason  uint    `json:"decode_bytes_reason"`
	DecodeBytesError   *string `json:"decode_bytes_error,omitempty"`
	DecodeReaderReason uint    `json:"decode_reader_reason"`
	DecodeReaderError  *string `json:"decode_reader_error,omitempty"`
}

type NodeRLPVector struct {
	Name     string `json:"name"`
	IPHex    string `json:"ip_hex"`
	IPStr    string `json:"ip_str"`
	UDP      uint16 `json:"udp"`
	TCP      uint16 `json:"tcp"`
	IDHex    string `json:"id_hex"`
	EnodeURL string `json:"enode_url"`
	RLPHex   string `json:"rlp_hex"`
}

type NodeDBKeyVector struct {
	Name           string `json:"name"`
	NodeIDHex      string `json:"node_id_hex"`
	Field          string `json:"field"`
	KeyHex         string `json:"key_hex"`
	SplitNodeIDHex string `json:"split_node_id_hex"`
	SplitField     string `json:"split_field"`
}

type NodeDBVarintVector struct {
	Name           string `json:"name"`
	Value          int64  `json:"value"`
	VarintHex      string `json:"varint_hex"`
	RoundtripValue int64  `json:"roundtrip_value"`
}

type NodeIDPeerIDVector struct {
	Name                  string `json:"name"`
	PrivKeyHex            string `json:"privkey_hex"`
	CompressedPubKeyHex   string `json:"compressed_pubkey_hex"`
	UncompressedPubKeyHex string `json:"uncompressed_pubkey_hex"`
	NodeIDHex             string `json:"node_id_hex"`
	PeerID                string `json:"peer_id"`
	PeerIDBytesHex        string `json:"peer_id_bytes_hex"`
	RoundtripNodeIDHex    string `json:"roundtrip_node_id_hex"`
}

type RLPxSecretsVector struct {
	ECDHESecretHex                string `json:"ecdhe_secret_hex"`
	AESSecretHex                  string `json:"aes_secret_hex"`
	MACSecretHex                  string `json:"mac_secret_hex"`
	TokenHex                      string `json:"token_hex"`
	InitiatorEgressMACInitialHex  string `json:"initiator_egress_mac_initial_sum_hex"`
	InitiatorIngressMACInitialHex string `json:"initiator_ingress_mac_initial_sum_hex"`
	ResponderEgressMACInitialHex  string `json:"responder_egress_mac_initial_sum_hex"`
	ResponderIngressMACInitialHex string `json:"responder_ingress_mac_initial_sum_hex"`
}

type RLPxFrameVector struct {
	Name                string `json:"name"`
	Direction           string `json:"direction"`
	Code                uint64 `json:"code"`
	PayloadRLPHex       string `json:"payload_rlp_hex"`
	WireBytesHex        string `json:"wire_bytes_hex"`
	HeaderCiphertextHex string `json:"header_ciphertext_hex"`
	HeaderMACHex        string `json:"header_mac_hex"`
	BodyCiphertextHex   string `json:"body_ciphertext_hex"`
	FrameMACHex         string `json:"frame_mac_hex"`
	PostEgressMACSumHex string `json:"post_egress_mac_sum_hex"`
}

type RLPxTranscriptVector struct {
	InitiatorStaticPrivKeyHex    string            `json:"initiator_static_privkey_hex"`
	InitiatorNodeIDHex           string            `json:"initiator_node_id_hex"`
	ResponderStaticPrivKeyHex    string            `json:"responder_static_privkey_hex"`
	ResponderNodeIDHex           string            `json:"responder_node_id_hex"`
	InitiatorEphemeralPrivKeyHex string            `json:"initiator_ephemeral_privkey_hex"`
	InitiatorEphemeralPubKeyHex  string            `json:"initiator_ephemeral_pubkey_hex"`
	InitiatorNonceHex            string            `json:"initiator_nonce_hex"`
	ResponderEphemeralPrivKeyHex string            `json:"responder_ephemeral_privkey_hex"`
	ResponderEphemeralPubKeyHex  string            `json:"responder_ephemeral_pubkey_hex"`
	ResponderNonceHex            string            `json:"responder_nonce_hex"`
	AuthPlaintextHex             string            `json:"auth_plaintext_hex"`
	AuthPacketHex                string            `json:"auth_packet_hex"`
	AuthRespPlaintextHex         string            `json:"auth_resp_plaintext_hex"`
	AuthRespPacketHex            string            `json:"auth_resp_packet_hex"`
	Secrets                      RLPxSecretsVector `json:"secrets"`
	Frames                       []RLPxFrameVector `json:"frames"`
}

// Virtual read-only overlay files injected into go-zenon/dev p2p packages at
// compile time so gen_p2p executes the exact unexported upstream functions
// without mutating the read-only go-zenon-dev snapshot.
const overlayDiscoverExportGo = `package discover

import (
	"crypto/ecdsa"
	"encoding/binary"
	"fmt"
	"net"
)

type OracleEndpoint struct {
	IP  net.IP
	UDP uint16
	TCP uint16
}

type OracleRPCNode struct {
	IP  net.IP
	UDP uint16
	TCP uint16
	ID  NodeID
}

type OracleDecodedPacket struct {
	PacketType byte
	FromID     NodeID
	MAC        []byte
	Version    uint
	From       *OracleEndpoint
	To         *OracleEndpoint
	ReplyTok   []byte
	Target     NodeID
	Nodes      []OracleRPCNode
	Expiration uint64
}

func OracleEncodePing(priv *ecdsa.PrivateKey, version uint, from, to OracleEndpoint, exp uint64) ([]byte, error) {
	return encodePacket(priv, pingPacket, ping{
		Version:    version,
		From:       rpcEndpoint{IP: from.IP, UDP: from.UDP, TCP: from.TCP},
		To:         rpcEndpoint{IP: to.IP, UDP: to.UDP, TCP: to.TCP},
		Expiration: exp,
	})
}

func OracleEncodePong(priv *ecdsa.PrivateKey, to OracleEndpoint, replyTok []byte, exp uint64) ([]byte, error) {
	return encodePacket(priv, pongPacket, pong{
		To:         rpcEndpoint{IP: to.IP, UDP: to.UDP, TCP: to.TCP},
		ReplyTok:   replyTok,
		Expiration: exp,
	})
}

func OracleEncodeFindnode(priv *ecdsa.PrivateKey, target NodeID, exp uint64) ([]byte, error) {
	return encodePacket(priv, findnodePacket, findnode{
		Target:     target,
		Expiration: exp,
	})
}

func OracleEncodeNeighbors(priv *ecdsa.PrivateKey, nodes []OracleRPCNode, exp uint64) ([]byte, error) {
	rnodes := make([]rpcNode, len(nodes))
	for i, n := range nodes {
		rnodes[i] = rpcNode{IP: n.IP, UDP: n.UDP, TCP: n.TCP, ID: n.ID}
	}
	return encodePacket(priv, neighborsPacket, neighbors{
		Nodes:      rnodes,
		Expiration: exp,
	})
}

func OracleDecodePacket(buf []byte) (*OracleDecodedPacket, error) {
	pkt, fromID, mac, err := decodePacket(buf)
	if err != nil {
		return nil, err
	}
	out := &OracleDecodedPacket{
		FromID: fromID,
		MAC:    mac,
	}
	switch p := pkt.(type) {
	case *ping:
		out.PacketType = pingPacket
		out.Version = p.Version
		out.From = &OracleEndpoint{IP: p.From.IP, UDP: p.From.UDP, TCP: p.From.TCP}
		out.To = &OracleEndpoint{IP: p.To.IP, UDP: p.To.UDP, TCP: p.To.TCP}
		out.Expiration = p.Expiration
	case *pong:
		out.PacketType = pongPacket
		out.To = &OracleEndpoint{IP: p.To.IP, UDP: p.To.UDP, TCP: p.To.TCP}
		out.ReplyTok = p.ReplyTok
		out.Expiration = p.Expiration
	case *findnode:
		out.PacketType = findnodePacket
		out.Target = p.Target
		out.Expiration = p.Expiration
	case *neighbors:
		out.PacketType = neighborsPacket
		out.Expiration = p.Expiration
		out.Nodes = make([]OracleRPCNode, len(p.Nodes))
		for i, rn := range p.Nodes {
			out.Nodes[i] = OracleRPCNode{IP: rn.IP, UDP: rn.UDP, TCP: rn.TCP, ID: rn.ID}
		}
	}
	return out, nil
}

func OracleNewNode(id NodeID, ip net.IP, udp, tcp uint16) *Node {
	return newNode(id, ip, udp, tcp)
}

func OracleMakeKey(id NodeID, field string) []byte {
	return makeKey(id, field)
}

func OracleSplitKey(key []byte) (NodeID, string) {
	return splitKey(key)
}

func OracleStoreFetchInt64(self NodeID, field string, val int64) ([]byte, int64, error) {
	ndb, err := newMemoryNodeDB(self)
	if err != nil {
		return nil, 0, err
	}
	defer ndb.close()
	key := makeKey(self, field)
	if err := ndb.storeInt64(key, val); err != nil {
		return nil, 0, err
	}
	raw, err := ndb.lvl.Get(key, nil)
	if err != nil {
		return nil, 0, err
	}
	got := ndb.fetchInt64(key)
	// Cross-check binary.PutVarint directly
	buf := make([]byte, binary.MaxVarintLen64)
	n := binary.PutVarint(buf, val)
	if len(raw) != n {
		return nil, 0, fmt.Errorf("varint length mismatch for %d: db=%d put=%d", val, len(raw), n)
	}
	for i := 0; i < n; i++ {
		if raw[i] != buf[i] {
			return nil, 0, fmt.Errorf("varint byte mismatch for %d at %d", val, i)
		}
	}
	return raw, got, nil
}
`

const overlayLibp2pExportGo = `package libp2p

import (
	"github.com/libp2p/go-libp2p/core/peer"
	"github.com/zenon-network/go-zenon/p2p/discover"
)

func OracleNodeIDFromPeerID(pid peer.ID) (discover.NodeID, error) {
	return nodeIDFromPeerID(pid)
}
`

const overlayLibp2pWireExportGo = `package libp2p

import (
	"bytes"
	"context"
	"encoding/binary"
	"fmt"
	"io"
	"net"
	"time"

	"github.com/flynn/noise"
	dhtpb "github.com/libp2p/go-libp2p-kad-dht/pb"
	libp2pcrypto "github.com/libp2p/go-libp2p/core/crypto"
	"github.com/libp2p/go-libp2p/core/peer"
	identifypb "github.com/libp2p/go-libp2p/p2p/protocol/identify/pb"
	noisetpt "github.com/libp2p/go-libp2p/p2p/security/noise"
	noisepb "github.com/libp2p/go-libp2p/p2p/security/noise/pb"
	ma "github.com/multiformats/go-multiaddr"
	"google.golang.org/protobuf/proto"
)

type OracleNoisePayload struct {
	Name, KeyType                     string
	PrivRaw, PubPB                    []byte
	PeerID                            string
	StaticPub, Payload, Sig           []byte
}

type OracleKadPeer struct {
	PeerID     string
	Addrs      [][]byte
	Connection int32
}

type OracleKadMessage struct {
	Name    string
	MsgType int32
	Key     []byte
	Closer  []OracleKadPeer
	PB      []byte
}

type OracleIdentify struct {
	ProtocolVersion, AgentVersion string
	PubPB                         []byte
	ListenAddrs                   [][]byte
	Observed                      []byte
	Protocols                     []string
	PB                            []byte
}

type OracleWire struct {
	Noise    []OracleNoisePayload
	Kad      []OracleKadMessage
	Identify OracleIdentify
}

// oracleNoiseSigPrefix is the libp2p Noise spec static-key signature prefix; every payload built
// with it is checked by a real go-libp2p Noise handshake in oracleVerifyNoisePayload.
const oracleNoiseSigPrefix = "noise-libp2p-static-key:"

func oracleRead32(rnd io.Reader) []byte {
	b := make([]byte, 32)
	if _, err := io.ReadFull(rnd, b); err != nil {
		panic(err)
	}
	return b
}

// OracleLibp2pWire builds post-Libp2pSpork wire vectors with the real go-libp2p and
// go-libp2p-kad-dht libraries go-zenon links.
func OracleLibp2pWire(rnd io.Reader) OracleWire {
	var w OracleWire

	edSeed := oracleRead32(rnd)
	edPriv, _, err := libp2pcrypto.GenerateEd25519Key(bytes.NewReader(edSeed))
	if err != nil {
		panic(err)
	}
	secpRaw := oracleRead32(rnd)
	secpPriv, err := libp2pcrypto.UnmarshalSecp256k1PrivateKey(secpRaw)
	if err != nil {
		panic(err)
	}
	for _, id := range []struct {
		name, keyType string
		raw           []byte
		priv          libp2pcrypto.PrivKey
	}{
		{"ed25519_identity", "ed25519", edSeed, edPriv},
		{"secp256k1_identity", "secp256k1", secpRaw, secpPriv},
	} {
		staticKP, err := noise.DH25519.GenerateKeypair(bytes.NewReader(oracleRead32(rnd)))
		if err != nil {
			panic(err)
		}
		pubPB, err := libp2pcrypto.MarshalPublicKey(id.priv.GetPublic())
		if err != nil {
			panic(err)
		}
		sig, err := id.priv.Sign(append([]byte(oracleNoiseSigPrefix), staticKP.Public...))
		if err != nil {
			panic(err)
		}
		payload, err := proto.Marshal(&noisepb.NoiseHandshakePayload{IdentityKey: pubPB, IdentitySig: sig})
		if err != nil {
			panic(err)
		}
		oracleVerifyNoisePayload(payload, staticKP, rnd)
		pid, err := peer.IDFromPrivateKey(id.priv)
		if err != nil {
			panic(err)
		}
		w.Noise = append(w.Noise, OracleNoisePayload{
			Name: id.name, KeyType: id.keyType, PrivRaw: id.raw, PubPB: pubPB,
			PeerID: pid.String(), StaticPub: staticKP.Public, Payload: payload, Sig: sig,
		})
	}

	secpPID, _ := peer.IDFromPrivateKey(secpPriv)
	edPID, _ := peer.IDFromPrivateKey(edPriv)
	req := dhtpb.NewMessage(dhtpb.Message_FIND_NODE, []byte(secpPID), 0)
	reqPB, err := req.Marshal()
	if err != nil {
		panic(err)
	}
	w.Kad = append(w.Kad, OracleKadMessage{Name: "find_node_request", MsgType: int32(dhtpb.Message_FIND_NODE), Key: []byte(secpPID), PB: reqPB})
	addr4 := ma.StringCast("/ip4/203.0.113.7/tcp/35995")
	addr6 := ma.StringCast("/ip6/2001:db8::7/tcp/35995")
	resp := dhtpb.NewMessage(dhtpb.Message_FIND_NODE, nil, 0)
	resp.CloserPeers = dhtpb.RawPeerInfosToPBPeers([]peer.AddrInfo{
		{ID: edPID, Addrs: []ma.Multiaddr{addr4, addr6}},
		{ID: secpPID, Addrs: []ma.Multiaddr{addr4}},
	})
	resp.CloserPeers[0].Connection = dhtpb.Message_CONNECTED
	respPB, err := resp.Marshal()
	if err != nil {
		panic(err)
	}
	var closer []OracleKadPeer
	for _, cp := range resp.CloserPeers {
		pi := dhtpb.PBPeerToPeerInfo(cp)
		var addrs [][]byte
		for _, a := range pi.Addrs {
			addrs = append(addrs, a.Bytes())
		}
		closer = append(closer, OracleKadPeer{PeerID: pi.ID.String(), Addrs: addrs, Connection: int32(cp.Connection)})
	}
	w.Kad = append(w.Kad, OracleKadMessage{Name: "find_node_response", MsgType: int32(dhtpb.Message_FIND_NODE), Closer: closer, PB: respPB})
	ping := dhtpb.NewMessage(dhtpb.Message_PING, nil, 0)
	pingPB, err := ping.Marshal()
	if err != nil {
		panic(err)
	}
	w.Kad = append(w.Kad, OracleKadMessage{Name: "ping_request", MsgType: int32(dhtpb.Message_PING), PB: pingPB})

	pv, av := "/znn/id/1.0.0", "go-zenon-oracle"
	edPubPB, _ := libp2pcrypto.MarshalPublicKey(edPriv.GetPublic())
	observed := ma.StringCast("/ip4/198.51.100.9/tcp/50000")
	protocols := []string{"/ipfs/id/1.0.0", "/ipfs/ping/1.0.0", "/znn/kad/1.0.0", "/znn/eth/1"}
	idPB, err := proto.Marshal(&identifypb.Identify{
		ProtocolVersion: &pv, AgentVersion: &av, PublicKey: edPubPB,
		ListenAddrs: [][]byte{addr4.Bytes(), addr6.Bytes()}, ObservedAddr: observed.Bytes(), Protocols: protocols,
	})
	if err != nil {
		panic(err)
	}
	w.Identify = OracleIdentify{
		ProtocolVersion: pv, AgentVersion: av, PubPB: edPubPB,
		ListenAddrs: [][]byte{addr4.Bytes(), addr6.Bytes()}, Observed: observed.Bytes(), Protocols: protocols, PB: idPB,
	}
	return w
}

// oracleVerifyNoisePayload runs a Noise XX handshake whose initiator (flynn/noise, the library
// go-libp2p wraps) sends payload against a real go-libp2p Noise responder, and panics unless
// go-libp2p accepts it (it re-derives the signed bytes with its own payloadSigPrefix).
func oracleVerifyNoisePayload(payload []byte, staticKP noise.DHKey, rnd io.Reader) {
	respPriv, _, err := libp2pcrypto.GenerateEd25519Key(rnd)
	if err != nil {
		panic(err)
	}
	tpt, err := noisetpt.New(noisetpt.ID, respPriv, nil)
	if err != nil {
		panic(err)
	}
	initConn, respConn := net.Pipe()
	defer initConn.Close()
	ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
	defer cancel()
	errc := make(chan error, 1)
	go func() {
		sc, err := tpt.SecureInbound(ctx, respConn, "")
		if err == nil {
			_ = sc.Close()
		}
		errc <- err
	}()
	hs, err := noise.NewHandshakeState(noise.Config{
		CipherSuite:   noise.NewCipherSuite(noise.DH25519, noise.CipherChaChaPoly, noise.HashSHA256),
		Pattern:       noise.HandshakeXX,
		Initiator:     true,
		StaticKeypair: staticKP,
		Random:        rnd,
	})
	if err != nil {
		panic(err)
	}
	writeMsg := func(m []byte) {
		var l [2]byte
		binary.BigEndian.PutUint16(l[:], uint16(len(m)))
		if _, err := initConn.Write(append(l[:], m...)); err != nil {
			panic(err)
		}
	}
	readMsg := func() []byte {
		var l [2]byte
		if _, err := io.ReadFull(initConn, l[:]); err != nil {
			panic(err)
		}
		b := make([]byte, binary.BigEndian.Uint16(l[:]))
		if _, err := io.ReadFull(initConn, b); err != nil {
			panic(err)
		}
		return b
	}
	m1, _, _, err := hs.WriteMessage(nil, nil)
	if err != nil {
		panic(err)
	}
	writeMsg(m1)
	if _, _, _, err := hs.ReadMessage(nil, readMsg()); err != nil {
		panic(err)
	}
	m3, _, _, err := hs.WriteMessage(nil, payload)
	if err != nil {
		panic(err)
	}
	writeMsg(m3)
	if err := <-errc; err != nil {
		panic(fmt.Sprintf("go-libp2p Noise responder rejected the handshake payload: %v", err))
	}
}
`

const overlayLegacyExportGo = `package legacy

import (
	"bytes"
	"crypto/ecdsa"
	"crypto/rand"
	"fmt"
	"io"

	"github.com/ethereum/go-ethereum/rlp"
	"github.com/zenon-network/go-zenon/p2p"
	"github.com/zenon-network/go-zenon/p2p/discover"
)

type OracleProtoHandshake struct {
	Version    uint64
	Name       string
	Caps       []p2p.Cap
	ListenPort uint64
	ID         discover.NodeID
}

func OracleEncodeProtoHandshake(hs OracleProtoHandshake) ([]byte, error) {
	return rlp.EncodeToBytes(protoHandshake{
		Version:    hs.Version,
		Name:       hs.Name,
		Caps:       hs.Caps,
		ListenPort: hs.ListenPort,
		ID:         hs.ID,
	})
}

func OracleDecodeProtoHandshake(raw []byte) (OracleProtoHandshake, error) {
	var hs protoHandshake
	if err := rlp.DecodeBytes(raw, &hs); err != nil {
		return OracleProtoHandshake{}, err
	}
	return OracleProtoHandshake{
		Version:    hs.Version,
		Name:       hs.Name,
		Caps:       hs.Caps,
		ListenPort: hs.ListenPort,
		ID:         hs.ID,
	}, nil
}

type OracleRLPxFrameSpec struct {
	Name      string
	Direction string // "init_to_resp" or "resp_to_init"
	Code      uint64
	Payload   []byte
}

type OracleRLPxFrameCaptured struct {
	Name           string
	Direction      string
	Code           uint64
	Payload        []byte
	WireBytes      []byte
	PostEgressSum  []byte
}

type OracleRLPxTranscript struct {
	InitEphemPriv          []byte
	InitEphemPub           []byte
	InitNonce              []byte
	RespEphemPriv          []byte
	RespEphemPub           []byte
	RespNonce              []byte
	AuthPlaintext          []byte
	AuthPacket             []byte
	AuthRespPlaintext      []byte
	AuthRespPacket         []byte
	ECDHESecret            []byte
	AESSecret              []byte
	MACSecret              []byte
	Token                  []byte
	InitEgressMACInitial   []byte
	InitIngressMACInitial  []byte
	RespEgressMACInitial   []byte
	RespIngressMACInitial  []byte
	Frames                 []OracleRLPxFrameCaptured
}

type memDuplexSide struct {
	r *bytes.Buffer
	w *bytes.Buffer
}

func (m *memDuplexSide) Read(p []byte) (int, error)  { return m.r.Read(p) }
func (m *memDuplexSide) Write(p []byte) (int, error) { return m.w.Write(p) }

func OracleRunRLPxTranscript(detReader io.Reader, initPriv, respPriv *ecdsa.PrivateKey, specs []OracleRLPxFrameSpec) (*OracleRLPxTranscript, error) {
	savedRand := rand.Reader
	rand.Reader = detReader
	defer func() { rand.Reader = savedRand }()

	respID := discover.PubkeyID(&respPriv.PublicKey)

	// 1. Initiator builds auth packet using real newInitiatorHandshake + authMsg
	ih, err := newInitiatorHandshake(respID)
	if err != nil {
		return nil, fmt.Errorf("newInitiatorHandshake: %w", err)
	}
	authPacket, err := ih.authMsg(initPriv, nil)
	if err != nil {
		return nil, fmt.Errorf("authMsg: %w", err)
	}
	authPlain, err := Decrypt(respPriv, authPacket)
	if err != nil {
		return nil, fmt.Errorf("Decrypt auth: %w", err)
	}

	// 2. Responder decodes auth and builds authResp using real decodeAuthMsg + authResp
	rh, err := decodeAuthMsg(respPriv, nil, authPacket)
	if err != nil {
		return nil, fmt.Errorf("decodeAuthMsg: %w", err)
	}
	authRespPacket, err := rh.authResp(respPriv, nil)
	if err != nil {
		return nil, fmt.Errorf("authResp: %w", err)
	}
	authRespPlain, err := Decrypt(initPriv, authRespPacket)
	if err != nil {
		return nil, fmt.Errorf("Decrypt authResp: %w", err)
	}

	// 3. Initiator decodes authResp
	if err := ih.decodeAuthResp(authRespPacket, initPriv); err != nil {
		return nil, fmt.Errorf("decodeAuthResp: %w", err)
	}

	// 4. Both sides derive secrets via real encHandshake.secrets()
	ecdheSecret, err := ih.randomPrivKey.GenerateShared(ih.remoteRandomPub, sskLen, sskLen)
	if err != nil {
		return nil, fmt.Errorf("GenerateShared: %w", err)
	}
	initSec, err := ih.secrets(authPacket, authRespPacket)
	if err != nil {
		return nil, fmt.Errorf("init secrets: %w", err)
	}
	respSec, err := rh.secrets(authPacket, authRespPacket)
	if err != nil {
		return nil, fmt.Errorf("resp secrets: %w", err)
	}
	if !bytes.Equal(initSec.AES, respSec.AES) || !bytes.Equal(initSec.MAC, respSec.MAC) || !bytes.Equal(initSec.Token, respSec.Token) {
		return nil, fmt.Errorf("initiator/responder derived secrets mismatch")
	}

	pad32 := func(b []byte) []byte {
		out := make([]byte, 32)
		copy(out[32-len(b):], b)
		return out
	}

	tr := &OracleRLPxTranscript{
		InitEphemPriv:         pad32(ih.randomPrivKey.D.Bytes()),
		InitEphemPub:          exportPubkey(&ih.randomPrivKey.PublicKey),
		InitNonce:             append([]byte(nil), ih.initNonce...),
		RespEphemPriv:         pad32(rh.randomPrivKey.D.Bytes()),
		RespEphemPub:          exportPubkey(&rh.randomPrivKey.PublicKey),
		RespNonce:             append([]byte(nil), rh.respNonce...),
		AuthPlaintext:         authPlain,
		AuthPacket:            authPacket,
		AuthRespPlaintext:     authRespPlain,
		AuthRespPacket:        authRespPacket,
		ECDHESecret:           ecdheSecret,
		AESSecret:             append([]byte(nil), initSec.AES...),
		MACSecret:             append([]byte(nil), initSec.MAC...),
		Token:                 append([]byte(nil), initSec.Token...),
		InitEgressMACInitial:  initSec.EgressMAC.Sum(nil),
		InitIngressMACInitial: initSec.IngressMAC.Sum(nil),
		RespEgressMACInitial:  respSec.EgressMAC.Sum(nil),
		RespIngressMACInitial: respSec.IngressMAC.Sum(nil),
	}

	// 5. Bidirectional framing through real newRLPXFrameRW WriteMsg / ReadMsg
	i2rBuf := new(bytes.Buffer)
	r2iBuf := new(bytes.Buffer)
	initRW := newRLPXFrameRW(&memDuplexSide{r: r2iBuf, w: i2rBuf}, initSec)
	respRW := newRLPXFrameRW(&memDuplexSide{r: i2rBuf, w: r2iBuf}, respSec)

	for idx, sp := range specs {
		if idx == 2 {
			// After bidirectional protocol handshakes, promote frame size limit
			initRW.raiseFrameLimit()
			respRW.raiseFrameLimit()
		}
		var sender, receiver *rlpxFrameRW
		var wireBuf *bytes.Buffer
		if sp.Direction == "init_to_resp" {
			sender, receiver, wireBuf = initRW, respRW, i2rBuf
		} else {
			sender, receiver, wireBuf = respRW, initRW, r2iBuf
		}
		wireBuf.Reset()
		msg := p2p.Msg{
			Code:    sp.Code,
			Size:    uint32(len(sp.Payload)),
			Payload: bytes.NewReader(sp.Payload),
		}
		if err := sender.WriteMsg(msg); err != nil {
			return nil, fmt.Errorf("WriteMsg %s: %w", sp.Name, err)
		}
		wireBytes := append([]byte(nil), wireBuf.Bytes()...)
		postSum := sender.egressMAC.Sum(nil)

		gotMsg, err := receiver.ReadMsg()
		if err != nil {
			return nil, fmt.Errorf("ReadMsg %s: %w", sp.Name, err)
		}
		gotPayload, err := io.ReadAll(gotMsg.Payload)
		if err != nil {
			return nil, fmt.Errorf("ReadAll %s: %w", sp.Name, err)
		}
		if gotMsg.Code != sp.Code || !bytes.Equal(gotPayload, sp.Payload) {
			return nil, fmt.Errorf("roundtrip mismatch on %s: code %d!=%d", sp.Name, gotMsg.Code, sp.Code)
		}
		if !bytes.Equal(postSum, receiver.ingressMAC.Sum(nil)) {
			return nil, fmt.Errorf("MAC divergence on %s: egress != ingress", sp.Name)
		}

		tr.Frames = append(tr.Frames, OracleRLPxFrameCaptured{
			Name:          sp.Name,
			Direction:     sp.Direction,
			Code:          sp.Code,
			Payload:       append([]byte(nil), sp.Payload...),
			WireBytes:     wireBytes,
			PostEgressSum: postSum,
		})
	}
	return tr, nil
}
`

func generateP2P() *P2PVectors {
	goZenonDir := resolveGoZenonDir()
	goBin := resolveGoBin()

	tmpDir, err := os.MkdirTemp("", "go-oracle-p2p-overlay-*")
	if err != nil {
		panic(fmt.Sprintf("p2p overlay mkdirtemp: %v", err))
	}
	defer os.RemoveAll(tmpDir)

	writeOverlayFile := func(name, content string) string {
		p := filepath.Join(tmpDir, name)
		if err := os.WriteFile(p, []byte(content), 0o644); err != nil {
			panic(err)
		}
		return p
	}

	discTmp := writeOverlayFile("discover_oracle_export.go", overlayDiscoverExportGo)
	libp2pTmp := writeOverlayFile("libp2p_oracle_export.go", overlayLibp2pExportGo)
	legacyTmp := writeOverlayFile("legacy_oracle_export.go", overlayLegacyExportGo)
	wireTmp := writeOverlayFile("libp2p_wire_oracle_export.go", overlayLibp2pWireExportGo)

	overlayDoc := map[string]interface{}{
		"Replace": map[string]string{
			filepath.Join(goZenonDir, "p2p", "discover", "oracle_export_gen.go"):    discTmp,
			filepath.Join(goZenonDir, "p2p", "libp2p", "oracle_export_gen.go"):      libp2pTmp,
			filepath.Join(goZenonDir, "p2p", "libp2p", "oracle_wire_export_gen.go"): wireTmp,
			filepath.Join(goZenonDir, "p2p", "legacy", "oracle_export_gen.go"):      legacyTmp,
		},
	}
	overlayBytes, err := json.MarshalIndent(overlayDoc, "", "  ")
	if err != nil {
		panic(err)
	}
	overlayPath := filepath.Join(tmpDir, "overlay.json")
	if err := os.WriteFile(overlayPath, overlayBytes, 0o644); err != nil {
		panic(err)
	}

	cmd := exec.Command(goBin, "run", "-tags", "p2p_oracle_overlay", "-overlay", overlayPath, ".", "-p2p-helper")
	// GODEBUG=cryptocustomrand=1 ensures Go 1.26+ ecdsa.GenerateKey honors our deterministic rand.Reader.
	env := os.Environ()
	godebugSet := false
	for i, kv := range env {
		if strings.HasPrefix(kv, "GODEBUG=") {
			env[i] = kv + ",cryptocustomrand=1"
			godebugSet = true
		}
	}
	if !godebugSet {
		env = append(env, "GODEBUG=cryptocustomrand=1")
	}
	cmd.Env = env

	var stdout, stderr bytes.Buffer
	cmd.Stdout = &stdout
	cmd.Stderr = &stderr
	if err := cmd.Run(); err != nil {
		panic(fmt.Sprintf("p2p helper failed: %v\nstdout:\n%s\nstderr:\n%s", err, stdout.String(), stderr.String()))
	}

	for _, line := range strings.Split(stdout.String(), "\n") {
		line = strings.TrimSpace(line)
		if strings.HasPrefix(line, p2pResultMarker) {
			payload := strings.TrimPrefix(line, p2pResultMarker)
			var out P2PVectors
			if err := json.Unmarshal([]byte(payload), &out); err != nil {
				panic(fmt.Sprintf("decode p2p helper JSON: %v", err))
			}
			return &out
		}
	}
	panic(fmt.Sprintf("p2p helper missing %s marker\nstdout:\n%s\nstderr:\n%s",
		p2pResultMarker, stdout.String(), stderr.String()))
}
