package main

import (
	"bytes"
	"context"
	"crypto/aes"
	"crypto/cipher"
	"crypto/rand"
	"encoding/binary"
	"fmt"
	"io"
	"math"
	"net"
	"sync"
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

	"github.com/0x3639/go-zenon-v1/internal/codec/rlp"
	"github.com/0x3639/go-zenon-v1/internal/crypto"
	"github.com/0x3639/go-zenon-v1/internal/p2p"
	"github.com/0x3639/go-zenon-v1/internal/p2p/legacy"
	"github.com/0x3639/go-zenon-v1/internal/p2p/libp2p"
)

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

// Libp2pWireVectors pins the post-Libp2pSpork wire encodings produced by the go-libp2p and
// go-libp2p-kad-dht modules go-zenon-v1 links.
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

// detSHA3Rand is an endless deterministic byte stream, SHA3-256(label || counter). One-byte reads
// return a constant and leave the stream alone, because the standard library issues them at random
// (randutil.MaybeReadByte).
type detSHA3Rand struct {
	label   []byte
	counter uint64
	buf     []byte
}

func newDetSHA3Rand(label string) *detSHA3Rand {
	return &detSHA3Rand{label: []byte(label)}
}

func (d *detSHA3Rand) Read(p []byte) (int, error) {
	if len(p) == 1 {
		p[0] = 0x55
		return 1, nil
	}
	for written := 0; written < len(p); {
		if len(d.buf) == 0 {
			var ctr [8]byte
			binary.BigEndian.PutUint64(ctr[:], d.counter)
			d.counter++
			block := crypto.SHA3256(d.label, ctr[:])
			d.buf = block[:]
		}
		n := copy(p[written:], d.buf)
		d.buf = d.buf[n:]
		written += n
	}
	return len(p), nil
}

// next returns the following n bytes of the stream.
func (d *detSHA3Rand) next(n int) []byte {
	b := make([]byte, n)
	_ = must(d.Read(b))
	return b
}

// scriptedRand hands out the given values, one per read, and fails on any other read size.
type scriptedRand struct{ values [][]byte }

func (r *scriptedRand) Read(p []byte) (int, error) {
	if len(r.values) == 0 || len(r.values[0]) != len(p) {
		return 0, fmt.Errorf("unexpected read of %d random bytes", len(p))
	}
	copy(p, r.values[0])
	r.values = r.values[1:]
	return len(p), nil
}

func p2pKey(seed [32]byte) *p2p.PrivateKey {
	return must(p2p.PrivateKeyFromBytes(seed[:]))
}

func generateP2P() *P2PVectors {
	out := &P2PVectors{
		Meta:              makeMeta("p2p"),
		DiscV4Packets:     []DiscV4PacketVector{},
		ProtoHandshakes:   []ProtoHandshakeVector{},
		DiscReasons:       []DiscReasonVector{},
		DiscReasonDecodes: []DiscReasonDecodeCase{},
		NodeRLPCases:      []NodeRLPVector{},
		NodeDBKeys:        []NodeDBKeyVector{},
		NodeDBVarints:     []NodeDBVarintVector{},
		NodeIDPeerIDPairs: []NodeIDPeerIDVector{},
	}

	privA := p2pKey(crypto.SHA3256([]byte("zenon-p2p-oracle-key-a")))
	privB := p2pKey(crypto.SHA3256([]byte("zenon-p2p-oracle-key-b")))
	privC := p2pKey(crypto.SHA3256([]byte("zenon-p2p-oracle-key-c")))

	out.DiscV4Packets = discV4Packets(privA, privB.NodeID(), privC.NodeID())
	out.ProtoHandshakes = protoHandshakes(privA.NodeID(), privB.NodeID())
	out.DiscReasons, out.DiscReasonDecodes = discReasons()
	out.NodeRLPCases = nodeRLPCases(privA.NodeID(), privB.NodeID(), privC.NodeID())
	out.NodeDBKeys, out.NodeDBVarints = nodeDBCases(privA.NodeID())
	out.NodeIDPeerIDPairs = nodeIDPeerIDPairs(privA, privB)

	hsInit, hsResp := mustHex(out.ProtoHandshakes[0].RLPHex), mustHex(out.ProtoHandshakes[1].RLPHex)
	out.RLPxTranscript = rlpxTranscript(privA, privB, rlpxFrameSpecs(hsInit, hsResp))

	out.Libp2pWire = libp2pWire(newDetSHA3Rand("zenon-p2p-a-libp2p-wire-v1"))
	return out
}

func discV4Packets(signer *p2p.PrivateKey, idB, idC p2p.NodeID) []DiscV4PacketVector {
	ip4 := func(s string) net.IP { return net.ParseIP(s).To4() }
	v4From := legacy.OracleEndpoint{IP: ip4("127.0.0.1"), UDP: 35995, TCP: 35995}
	v4To := legacy.OracleEndpoint{IP: ip4("192.0.2.10"), UDP: 35995, TCP: 35996}
	v6From := legacy.OracleEndpoint{IP: net.ParseIP("::1"), UDP: 35995, TCP: 35995}
	v6To := legacy.OracleEndpoint{IP: net.ParseIP("2001:db8::1"), UDP: 35995, TCP: 35995}

	endpoint := func(ep legacy.OracleEndpoint) *DiscV4EndpointVector {
		return &DiscV4EndpointVector{IPHex: toHex(ep.IP), IPStr: ep.IP.String(), UDP: ep.UDP, TCP: ep.TCP}
	}

	var packets []DiscV4PacketVector
	// add signs payload, then fills the vector from what go-zenon-v1 decodes out of the packet.
	add := func(name, kind string, ptype byte, payload []byte) [32]byte {
		raw, mac, err := legacy.EncodeDiscV4Packet(signer, ptype, payload)
		mustNoErr(err)
		fromID, decodedMAC, decodedType, decoded, err := legacy.DecodeDiscV4Packet(raw)
		mustNoErr(err)
		if fromID != signer.NodeID() || decodedMAC != mac || !bytes.Equal(decoded, payload) {
			panic("discv4 roundtrip mismatch on " + name)
		}
		scalar := signer.Bytes()
		signerID := signer.NodeID()
		v := DiscV4PacketVector{
			Name:               name,
			PacketType:         decodedType,
			PacketKind:         kind,
			SignerPrivKeyHex:   toHex(scalar[:]),
			SignerNodeIDHex:    toHex(signerID[:]),
			RawPacketHex:       toHex(raw),
			MACHex:             toHex(raw[:32]),
			SigHex:             toHex(raw[32:97]),
			RLPPayloadHex:      toHex(raw[98:]),
			RecoveredNodeIDHex: toHex(fromID[:]),
			DecodedMACHex:      toHex(decodedMAC[:]),
			Nodes:              []DiscV4NodeVector{},
		}
		switch ptype {
		case legacy.PacketPing:
			pkt := must(legacy.OracleDecodePing(decoded))
			version := uint(pkt.Version)
			v.Version, v.From, v.To, v.Expiration = &version, endpoint(pkt.From), endpoint(pkt.To), pkt.Expiration
		case legacy.PacketPong:
			pkt := must(legacy.OracleDecodePong(decoded))
			v.To, v.ReplyTokHex, v.Expiration = endpoint(pkt.To), toHex(pkt.ReplyTok[:]), pkt.Expiration
		case legacy.PacketFindNode:
			pkt := must(legacy.OracleDecodeFindNode(decoded))
			v.TargetHex, v.Expiration = toHex(pkt.Target[:]), pkt.Expiration
		case legacy.PacketNeighbors:
			pkt := must(legacy.OracleDecodeNeighbors(decoded))
			v.Expiration = pkt.Expiration
			for _, n := range pkt.Nodes {
				v.Nodes = append(v.Nodes, DiscV4NodeVector{
					IPHex: toHex(n.IP), IPStr: n.IP.String(), UDP: n.UDP, TCP: n.TCP, NodeIDHex: toHex(n.ID[:]),
				})
			}
		}
		packets = append(packets, v)
		return mac
	}

	pingMAC := add("ping_ipv4", "ping", legacy.PacketPing, legacy.OracleEncodePing(legacy.OraclePing{
		Version: legacy.DiscV4Version, From: v4From, To: v4To, Expiration: 1700000020,
	}))
	add("ping_ipv6", "ping", legacy.PacketPing, legacy.OracleEncodePing(legacy.OraclePing{
		Version: legacy.DiscV4Version, From: v6From, To: v6To, Expiration: 1700000021,
	}))
	add("pong_ipv4", "pong", legacy.PacketPong, legacy.OracleEncodePong(legacy.OraclePong{
		To: v4To, ReplyTok: pingMAC, Expiration: 1700000025,
	}))
	add("findnode", "findnode", legacy.PacketFindNode, legacy.OracleEncodeFindNode(legacy.OracleFindNode{
		Target: idB, Expiration: 1700000030,
	}))
	add("neighbors_two_nodes", "neighbors", legacy.PacketNeighbors, legacy.OracleEncodeNeighbors(legacy.OracleNeighbors{
		Nodes: []*p2p.Enode{
			{IP: ip4("192.0.2.10"), UDP: 35995, TCP: 35995, ID: idB},
			{IP: net.ParseIP("2001:db8::2"), UDP: 35997, TCP: 35998, ID: idC},
		},
		Expiration: 1700000035,
	}))
	add("neighbors_empty", "neighbors", legacy.PacketNeighbors, legacy.OracleEncodeNeighbors(legacy.OracleNeighbors{
		Expiration: 1700000036,
	}))
	return packets
}

func protoHandshakes(idA, idB p2p.NodeID) []ProtoHandshakeVector {
	var vectors []ProtoHandshakeVector
	for _, s := range []struct {
		name string
		hs   p2p.ProtoHandshake
	}{
		{"standard_znn_61", p2p.ProtoHandshake{
			Version: 4, Name: "zenon/v0.0.10", Caps: []p2p.Cap{{Name: "znn", Version: 61}}, ListenPort: 35995, ID: idA,
		}},
		{"zero_listen_port_multi_cap", p2p.ProtoHandshake{
			Version: 4, Name: "znn-node", Caps: []p2p.Cap{{Name: "eth", Version: 66}, {Name: "znn", Version: 61}}, ID: idB,
		}},
		{"empty_caps_and_name", p2p.ProtoHandshake{Version: 4, ID: idA}},
	} {
		raw := p2p.EncodeProtoHandshake(s.hs)
		back := must(p2p.DecodeProtoHandshake(raw))
		if mustJSONString(back) != mustJSONString(s.hs) {
			panic("protoHandshake roundtrip mismatch on " + s.name)
		}
		caps := []P2PCapVector{}
		for _, c := range s.hs.Caps {
			caps = append(caps, P2PCapVector{Name: c.Name, Version: c.Version})
		}
		vectors = append(vectors, ProtoHandshakeVector{
			Name:       s.name,
			Version:    s.hs.Version,
			ClientName: s.hs.Name,
			Caps:       caps,
			ListenPort: s.hs.ListenPort,
			IDHex:      toHex(s.hs.ID[:]),
			RLPHex:     toHex(raw),
		})
	}
	return vectors
}

func discReasons() (reasons []DiscReasonVector, decodes []DiscReasonDecodeCase) {
	for _, r := range []p2p.DiscReason{
		p2p.DiscRequested,
		p2p.DiscNetworkError,
		p2p.DiscProtocolError,
		p2p.DiscUselessPeer,
		p2p.DiscTooManyPeers,
		p2p.DiscAlreadyConnected,
		p2p.DiscIncompatibleVersion,
		p2p.DiscInvalidIdentity,
		p2p.DiscQuitting,
		p2p.DiscUnexpectedIdentity,
		p2p.DiscSelf,
		p2p.DiscReadTimeout,
		p2p.DiscSubprotocolError,
		p2p.DiscReason(16),
		p2p.DiscReason(255),
	} {
		raw := p2p.EncodeDiscReason(r)
		if must(p2p.DecodeDiscReason(raw)) != r {
			panic(fmt.Sprintf("DiscReason roundtrip failed for %d", r))
		}
		reasons = append(reasons, DiscReasonVector{Code: uint(r), Name: r.String(), RLPHex: toHex(raw)})
	}

	for _, c := range []struct{ name, hex string }{
		{"valid_disc_requested", "c180"},
		{"valid_disc_quitting", "c108"},
		{"extra_list_element_c20304", "c20304"},
		{"trailing_byte_c10300", "c10300"},
		{"empty_list_c0", "c0"},
		{"truncated_list_c203", "c203"},
		{"non_list_03", "03"},
		{"empty_bytes", ""},
	} {
		// go-zenon-v1 has one decoder, so the "bytes" and "reader" results are the same call. A peer
		// loop uses the reason and ignores the error (legacy/server.go readLoop, libp2p/peer.go).
		reason, err := p2p.DecodeDiscReason(mustHex(c.hex))
		decodes = append(decodes, DiscReasonDecodeCase{
			Name:               c.name,
			InputHex:           c.hex,
			DecodeBytesReason:  uint(reason),
			DecodeBytesError:   errStr(err),
			DecodeReaderReason: uint(reason),
			DecodeReaderError:  errStr(err),
		})
	}
	return reasons, decodes
}

func nodeRLPCases(idA, idB, idC p2p.NodeID) []NodeRLPVector {
	var vectors []NodeRLPVector
	for _, s := range []struct {
		name string
		node p2p.Enode
	}{
		{"ipv4_same_ports", p2p.Enode{ID: idA, IP: net.ParseIP("192.0.2.10").To4(), UDP: 35995, TCP: 35995}},
		{"ipv4_diff_ports", p2p.Enode{ID: idB, IP: net.ParseIP("10.3.58.6").To4(), UDP: 30301, TCP: 30303}},
		{"ipv6_loopback", p2p.Enode{ID: idA, IP: net.ParseIP("::1"), UDP: 35995, TCP: 35995}},
		{"ipv6_global_diff_ports", p2p.Enode{ID: idC, IP: net.ParseIP("2001:db8::42"), UDP: 35996, TCP: 35995}},
		{"zero_ip_and_ports", p2p.Enode{ID: idA}},
	} {
		raw := legacy.OracleEncodeEnode(&s.node)
		ipStr, enodeURL := "", s.node.String()
		if s.node.IP != nil {
			ipStr = s.node.IP.String()
			for _, back := range []*p2p.Enode{must(legacy.OracleDecodeEnode(raw)), must(p2p.ParseEnode(enodeURL))} {
				if back.ID != s.node.ID || !back.IP.Equal(s.node.IP) || back.UDP != s.node.UDP || back.TCP != s.node.TCP {
					panic("enode roundtrip mismatch on " + s.name)
				}
			}
		} else if _, err := legacy.OracleDecodeEnode(raw); err == nil {
			panic("an enode record without IP decoded")
		}
		vectors = append(vectors, NodeRLPVector{
			Name:     s.name,
			IPHex:    toHex(s.node.IP),
			IPStr:    ipStr,
			UDP:      s.node.UDP,
			TCP:      s.node.TCP,
			IDHex:    toHex(s.node.ID[:]),
			EnodeURL: enodeURL,
			RLPHex:   toHex(raw),
		})
	}
	return vectors
}

func nodeDBCases(id p2p.NodeID) (keys []NodeDBKeyVector, varints []NodeDBVarintVector) {
	version, discover, lastPing, lastPong, findFail := legacy.OracleNodeDBKeys()
	// The version key belongs to no node; the zero node id stands for that, as in go-zenon's makeKey.
	keys = append(keys, NodeDBKeyVector{
		Name:           "nil_id_version",
		NodeIDHex:      toHex(make([]byte, 64)),
		Field:          string(version),
		KeyHex:         toHex(version),
		SplitNodeIDHex: toHex(make([]byte, 64)),
		SplitField:     string(version),
	})
	for _, c := range []struct {
		name  string
		field []byte
	}{
		{"node_discover_root", discover},
		{"node_discover_lastping", lastPing},
		{"node_discover_lastpong", lastPong},
		{"node_discover_findfail", findFail},
		{"node_empty_field", nil},
	} {
		key := legacy.OracleMakeNodeKey(id, c.field)
		// splitNodeKey reports a key without a field as not being a node key (zero id, no field).
		splitID, splitField, _ := legacy.OracleSplitNodeKey(key)
		keys = append(keys, NodeDBKeyVector{
			Name:           c.name,
			NodeIDHex:      toHex(id[:]),
			Field:          string(c.field),
			KeyHex:         toHex(key),
			SplitNodeIDHex: toHex(splitID[:]),
			SplitField:     string(splitField),
		})
	}

	for _, c := range []struct {
		name  string
		value int64
	}{
		{"zero", 0},
		{"one", 1},
		{"neg_one", -1},
		{"two", 2},
		{"neg_two", -2},
		{"version_4", legacy.NodeDBVersion},
		{"pos_63", 63},
		{"neg_64", -64},
		{"pos_64", 64},
		{"neg_65", -65},
		{"pos_127", 127},
		{"neg_128", -128},
		{"unix_ts", 1700000000},
		{"neg_unix_ts", -1700000000},
		{"max_int64", math.MaxInt64},
		{"min_int64", math.MinInt64},
	} {
		raw, got, err := legacy.OracleStoreInt64(id, []byte(":varint:"+c.name), c.value)
		mustNoErr(err)
		if got != c.value {
			panic("node database varint roundtrip mismatch on " + c.name)
		}
		varints = append(varints, NodeDBVarintVector{Name: c.name, Value: c.value, VarintHex: toHex(raw), RoundtripValue: got})
	}
	return keys, varints
}

func nodeIDPeerIDPairs(privA, privB *p2p.PrivateKey) []NodeIDPeerIDVector {
	scalar := func(v uint32) (s [32]byte) {
		binary.BigEndian.PutUint32(s[28:], v)
		return s
	}
	// The smallest scalar whose public X coordinate starts with a zero byte.
	var shortX *p2p.PrivateKey
	for i := uint32(1); shortX == nil; i++ {
		if k := p2pKey(scalar(i)); k.NodeID()[0] == 0 {
			shortX = k
		}
	}

	var pairs []NodeIDPeerIDVector
	for _, c := range []struct {
		name string
		priv *p2p.PrivateKey
	}{
		{"key_a", privA},
		{"key_b", privB},
		{"key_scalar_1_padded_priv", p2pKey(scalar(1))},
		{"key_leading_zero_x_coord", shortX},
	} {
		id := c.priv.NodeID()
		pid := must(libp2p.PeerIDFromNodeID(id))
		if fromKey := must(peer.IDFromPrivateKey(must(libp2p.Secp256k1PrivKeyToLibp2p(c.priv)))); fromKey != pid {
			panic("peer id differs between node id and private key on " + c.name)
		}
		back := must(libp2p.NodeIDFromPeerID(pid))
		raw, compressed, uncompressed := c.priv.Bytes(), must(c.priv.CompressedPublicKey33()), c.priv.PublicKey65()
		pairs = append(pairs, NodeIDPeerIDVector{
			Name:                  c.name,
			PrivKeyHex:            toHex(raw[:]),
			CompressedPubKeyHex:   toHex(compressed[:]),
			UncompressedPubKeyHex: toHex(uncompressed[:]),
			NodeIDHex:             toHex(id[:]),
			PeerID:                pid.String(),
			PeerIDBytesHex:        toHex([]byte(pid)),
			RoundtripNodeIDHex:    toHex(back[:]),
		})
	}
	return pairs
}

type rlpxFrameSpec struct {
	name      string
	initiator bool // sent by the initiator
	code      uint64
	payload   []byte
}

func rlpxFrameSpecs(hsInit, hsResp []byte) []rlpxFrameSpec {
	emptyList := rlp.AppendList(nil, nil)
	// 40 payload bytes spread the frame over several AES blocks and leave non-zero padding.
	var fields []byte
	fields = rlp.AppendUint64(fields, 1)
	fields = rlp.AppendBytes(fields, bytes.Repeat([]byte{0xde, 0xad, 0xbe, 0xef}, 10))
	fields = rlp.AppendBytes(fields, []byte("zenon-rlpx-parity"))
	multiBlock := rlp.AppendList(nil, fields)
	// Code (1 byte) and payload (31 bytes) fill exactly two AES blocks: no padding.
	exact := make([]byte, 30)
	for i := range exact {
		exact[i] = byte(0x10 + i)
	}
	exactBlock := rlp.AppendBytes(nil, exact)

	return []rlpxFrameSpec{
		{"init_proto_handshake", true, p2p.HandshakeMsgCode, hsInit},
		{"resp_proto_handshake", false, p2p.HandshakeMsgCode, hsResp},
		{"init_ping", true, p2p.PingMsgCode, emptyList},
		{"resp_pong", false, p2p.PongMsgCode, emptyList},
		{"init_subproto_multiblock", true, 0x10, multiBlock},
		{"resp_subproto_exact_block", false, 0x11, exactBlock},
		{"resp_disc_quitting", false, p2p.DiscMsgCode, p2p.EncodeDiscReason(p2p.DiscQuitting)},
	}
}

// recordingConn keeps the bytes written to it.
type recordingConn struct {
	net.Conn
	mu      sync.Mutex
	written []byte
}

func (c *recordingConn) Write(b []byte) (int, error) {
	c.mu.Lock()
	c.written = append(c.written, b...)
	c.mu.Unlock()
	return c.Conn.Write(b)
}

func (c *recordingConn) take() []byte {
	c.mu.Lock()
	defer c.mu.Unlock()
	b := c.written
	c.written = nil
	return b
}

// rlpxTranscript runs go-zenon-v1's initiator and responder handshake and frame codec against each
// other over a pipe, with crypto/rand replaced by a fixed stream.
func rlpxTranscript(initPriv, respPriv *p2p.PrivateKey, specs []rlpxFrameSpec) RLPxTranscriptVector {
	stream := newDetSHA3Rand("zenon-rlpx-deterministic-stream-v1")
	initNonce, initEphemKey, authKey, authIV := stream.next(32), stream.next(32), stream.next(32), stream.next(16)
	respEphemKey, respNonce, authRespKey, authRespIV := stream.next(32), stream.next(32), stream.next(32), stream.next(16)
	// The order in which go-zenon-v1 draws them.
	script := &scriptedRand{values: [][]byte{
		initNonce, initEphemKey, authKey, authIV,
		respNonce, respEphemKey, authRespKey, authRespIV,
	}}
	saved := rand.Reader
	rand.Reader = script
	defer func() { rand.Reader = saved }()

	initPipe, respPipe := net.Pipe()
	defer initPipe.Close()
	defer respPipe.Close()
	initConn, respConn := &recordingConn{Conn: initPipe}, &recordingConn{Conn: respPipe}

	type handshake struct {
		conn *legacy.RLPxConn
		err  error
	}
	respDone := make(chan handshake, 1)
	go func() {
		c, err := legacy.DoEncHandshakeServer(respConn, respPriv)
		respDone <- handshake{c, err}
	}()
	init := must(legacy.DoEncHandshakeClient(initConn, initPriv, respPriv.NodeID()))
	respHS := <-respDone
	resp := must(respHS.conn, respHS.err)
	if init.RemoteID() != respPriv.NodeID() || resp.RemoteID() != initPriv.NodeID() {
		panic("RLPx handshake identified the wrong peer")
	}

	if len(script.values) != 0 {
		panic("the RLPx handshake drew fewer random values than scripted")
	}
	initEphem, respEphem := must(p2p.PrivateKeyFromBytes(initEphemKey)), must(p2p.PrivateKeyFromBytes(respEphemKey))

	authPacket, authRespPacket := initConn.take(), respConn.take()
	initScalar, respScalar := initPriv.Bytes(), respPriv.Bytes()
	authPlain := must(legacy.DecryptECIES(respScalar, authPacket))
	authRespPlain := must(legacy.DecryptECIES(initScalar, authRespPacket))
	initEphemID, respEphemID := initEphem.NodeID(), respEphem.NodeID()
	if !bytes.Equal(authPlain[161:193], initNonce) || !bytes.Equal(authRespPlain[:64], respEphemID[:]) ||
		!bytes.Equal(authRespPlain[64:96], respNonce) {
		panic("RLPx handshake packets do not carry the recorded random values")
	}

	// go-zenon-v1 keeps no copy of the derived secrets (newRLPxConnFromSecrets), so they are derived
	// here with its Keccak-256. The MAC sums and the first frame below prove both secrets; the token
	// (go-zenon's session token) is not used by go-zenon-v1 at all.
	initEphemScalar, respEphemPub := initEphem.Bytes(), respEphem.PublicKey65()
	ecdhe := must(crypto.ECDHX(initEphemScalar, respEphemPub[:]))
	nonceHash := crypto.Keccak256(respNonce, initNonce)
	shared := crypto.Keccak256(ecdhe[:], nonceHash[:])
	aesSecret := crypto.Keccak256(ecdhe[:], shared[:])
	macSecret := crypto.Keccak256(ecdhe[:], aesSecret[:])
	token := crypto.Keccak256(shared[:])

	initEgress, initIngress := legacy.OracleMACSums(init)
	respEgress, respIngress := legacy.OracleMACSums(resp)
	macSeed := func(nonce, packet []byte) [32]byte {
		seed := macSecret
		for i := range seed {
			seed[i] ^= nonce[i]
		}
		return crypto.SHA3256(seed[:], packet)
	}
	if initEgress != macSeed(respNonce, authPacket) || initIngress != macSeed(initNonce, authRespPacket) ||
		respEgress != initIngress || respIngress != initEgress {
		panic("derived RLPx MAC secret does not match the connection")
	}

	var frames []RLPxFrameVector
	for i, s := range specs {
		if i == 2 { // both protocol handshakes are done
			init.SetHandshakeComplete()
			resp.SetHandshakeComplete()
		}
		sender, receiver, wire, direction := init, resp, initConn, "init_to_resp"
		if !s.initiator {
			sender, receiver, wire, direction = resp, init, respConn, "resp_to_init"
		}
		sent := make(chan error, 1)
		go func() { sent <- sender.WriteMsg(p2p.Msg{Code: s.code, Payload: s.payload}) }()
		got := must(receiver.ReadMsg())
		mustNoErr(<-sent)
		if got.Code != s.code || !bytes.Equal(got.Payload, s.payload) {
			panic("RLPx frame roundtrip mismatch on " + s.name)
		}
		egress, _ := legacy.OracleMACSums(sender)
		if _, ingress := legacy.OracleMACSums(receiver); ingress != egress {
			panic("RLPx MAC divergence on " + s.name)
		}
		b := wire.take()
		if i == 0 {
			hdr := make([]byte, 16)
			cipher.NewCTR(must(aes.NewCipher(aesSecret[:])), make([]byte, 16)).XORKeyStream(hdr, b[:16])
			if size := int(hdr[0])<<16 | int(hdr[1])<<8 | int(hdr[2]); size != 1+len(s.payload) {
				panic("derived RLPx AES secret does not decrypt the first header")
			}
		}
		frames = append(frames, RLPxFrameVector{
			Name:                s.name,
			Direction:           direction,
			Code:                s.code,
			PayloadRLPHex:       toHex(s.payload),
			WireBytesHex:        toHex(b),
			HeaderCiphertextHex: toHex(b[:16]),
			HeaderMACHex:        toHex(b[16:32]),
			BodyCiphertextHex:   toHex(b[32 : len(b)-16]),
			FrameMACHex:         toHex(b[len(b)-16:]),
			PostEgressMACSumHex: toHex(egress[:]),
		})
	}

	initID, respID, respEphemScalar := initPriv.NodeID(), respPriv.NodeID(), respEphem.Bytes()
	return RLPxTranscriptVector{
		InitiatorStaticPrivKeyHex:    toHex(initScalar[:]),
		InitiatorNodeIDHex:           toHex(initID[:]),
		ResponderStaticPrivKeyHex:    toHex(respScalar[:]),
		ResponderNodeIDHex:           toHex(respID[:]),
		InitiatorEphemeralPrivKeyHex: toHex(initEphemScalar[:]),
		InitiatorEphemeralPubKeyHex:  toHex(initEphemID[:]),
		InitiatorNonceHex:            toHex(initNonce),
		ResponderEphemeralPrivKeyHex: toHex(respEphemScalar[:]),
		ResponderEphemeralPubKeyHex:  toHex(respEphemID[:]),
		ResponderNonceHex:            toHex(respNonce),
		AuthPlaintextHex:             toHex(authPlain),
		AuthPacketHex:                toHex(authPacket),
		AuthRespPlaintextHex:         toHex(authRespPlain),
		AuthRespPacketHex:            toHex(authRespPacket),
		Secrets: RLPxSecretsVector{
			ECDHESecretHex:                toHex(ecdhe[:]),
			AESSecretHex:                  toHex(aesSecret[:]),
			MACSecretHex:                  toHex(macSecret[:]),
			TokenHex:                      toHex(token[:]),
			InitiatorEgressMACInitialHex:  toHex(initEgress[:]),
			InitiatorIngressMACInitialHex: toHex(initIngress[:]),
			ResponderEgressMACInitialHex:  toHex(respEgress[:]),
			ResponderIngressMACInitialHex: toHex(respIngress[:]),
		},
		Frames: frames,
	}
}

// libp2pWire builds the post-Libp2pSpork messages with the go-libp2p and go-libp2p-kad-dht
// versions go-zenon-v1 links.
func libp2pWire(rnd io.Reader) Libp2pWireVectors {
	var out Libp2pWireVectors
	read32 := func() []byte {
		b := make([]byte, 32)
		_ = must(io.ReadFull(rnd, b))
		return b
	}

	edSeed := read32()
	edPriv, _, err := libp2pcrypto.GenerateEd25519Key(bytes.NewReader(edSeed))
	mustNoErr(err)
	secpRaw := read32()
	secpPriv := must(libp2pcrypto.UnmarshalSecp256k1PrivateKey(secpRaw))
	edPID, secpPID := must(peer.IDFromPrivateKey(edPriv)), must(peer.IDFromPrivateKey(secpPriv))
	edPubPB := must(libp2pcrypto.MarshalPublicKey(edPriv.GetPublic()))

	for _, id := range []struct {
		name, keyType string
		raw           []byte
		priv          libp2pcrypto.PrivKey
	}{
		{"ed25519_identity", "ed25519", edSeed, edPriv},
		{"secp256k1_identity", "secp256k1", secpRaw, secpPriv},
	} {
		static := must(noise.DH25519.GenerateKeypair(bytes.NewReader(read32())))
		pubPB := must(libp2pcrypto.MarshalPublicKey(id.priv.GetPublic()))
		// The prefix comes from the libp2p Noise spec; the handshake below proves it is the right one.
		sig := must(id.priv.Sign(append([]byte("noise-libp2p-static-key:"), static.Public...)))
		payload := must(proto.Marshal(&noisepb.NoiseHandshakePayload{IdentityKey: pubPB, IdentitySig: sig}))
		verifyNoisePayload(payload, static, rnd)
		out.NoisePayloads = append(out.NoisePayloads, NoisePayloadVector{
			Name:           id.name,
			KeyType:        id.keyType,
			PrivateKeyHex:  toHex(id.raw),
			PublicKeyPBHex: toHex(pubPB),
			PeerID:         must(peer.IDFromPrivateKey(id.priv)).String(),
			StaticPubHex:   toHex(static.Public),
			PayloadPBHex:   toHex(payload),
			IdentitySigHex: toHex(sig),
		})
	}

	addKad := func(name string, m *dhtpb.Message) {
		var closer []KadPeerVector
		for _, p := range m.CloserPeers {
			info := dhtpb.PBPeerToPeerInfo(p)
			v := KadPeerVector{PeerID: info.ID.String(), Connection: int32(p.Connection)}
			for _, a := range info.Addrs {
				v.AddrsHex = append(v.AddrsHex, toHex(a.Bytes()))
			}
			closer = append(closer, v)
		}
		out.KadMessages = append(out.KadMessages, KadMessageVector{
			Name: name, MsgType: int32(m.Type), KeyHex: toHex(m.Key), CloserPeers: closer, PBHex: toHex(must(proto.Marshal(m))),
		})
	}
	addr4, addr6 := ma.StringCast("/ip4/203.0.113.7/tcp/35995"), ma.StringCast("/ip6/2001:db8::7/tcp/35995")
	addKad("find_node_request", dhtpb.NewMessage(dhtpb.Message_FIND_NODE, []byte(secpPID), 0))
	resp := dhtpb.NewMessage(dhtpb.Message_FIND_NODE, nil, 0)
	resp.CloserPeers = dhtpb.RawPeerInfosToPBPeers([]peer.AddrInfo{
		{ID: edPID, Addrs: []ma.Multiaddr{addr4, addr6}},
		{ID: secpPID, Addrs: []ma.Multiaddr{addr4}},
	})
	resp.CloserPeers[0].Connection = dhtpb.Message_CONNECTED
	addKad("find_node_response", resp)
	addKad("ping_request", dhtpb.NewMessage(dhtpb.Message_PING, nil, 0))

	protocolVersion, agentVersion := "/znn/id/1.0.0", "go-zenon-oracle"
	observed := ma.StringCast("/ip4/198.51.100.9/tcp/50000")
	protocols := []string{"/ipfs/id/1.0.0", "/ipfs/ping/1.0.0", "/znn/kad/1.0.0", "/znn/eth/1"}
	out.Identify = IdentifyVector{
		ProtocolVersion: protocolVersion,
		AgentVersion:    agentVersion,
		PublicKeyPBHex:  toHex(edPubPB),
		ListenAddrsHex:  []string{toHex(addr4.Bytes()), toHex(addr6.Bytes())},
		ObservedAddrHex: toHex(observed.Bytes()),
		Protocols:       protocols,
		PBHex: toHex(must(proto.Marshal(&identifypb.Identify{
			ProtocolVersion: &protocolVersion,
			AgentVersion:    &agentVersion,
			PublicKey:       edPubPB,
			ListenAddrs:     [][]byte{addr4.Bytes(), addr6.Bytes()},
			ObservedAddr:    observed.Bytes(),
			Protocols:       protocols,
		}))),
	}
	return out
}

// verifyNoisePayload sends payload as the initiator of a Noise XX handshake to a real go-libp2p
// responder and panics unless the responder accepts it.
func verifyNoisePayload(payload []byte, static noise.DHKey, rnd io.Reader) {
	respPriv, _, err := libp2pcrypto.GenerateEd25519Key(rnd)
	mustNoErr(err)
	transport := must(noisetpt.New(noisetpt.ID, respPriv, nil))
	initConn, respConn := net.Pipe()
	defer initConn.Close()
	ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
	defer cancel()
	accepted := make(chan error, 1)
	go func() {
		conn, err := transport.SecureInbound(ctx, respConn, "")
		if err == nil {
			_ = conn.Close()
		}
		accepted <- err
	}()
	hs := must(noise.NewHandshakeState(noise.Config{
		CipherSuite:   noise.NewCipherSuite(noise.DH25519, noise.CipherChaChaPoly, noise.HashSHA256),
		Pattern:       noise.HandshakeXX,
		Initiator:     true,
		StaticKeypair: static,
		Random:        rnd,
	}))
	write := func(payload []byte) {
		m, _, _, err := hs.WriteMessage(nil, payload)
		mustNoErr(err)
		_ = must(initConn.Write(append(binary.BigEndian.AppendUint16(nil, uint16(len(m))), m...)))
	}
	write(nil)
	var size [2]byte
	_ = must(io.ReadFull(initConn, size[:]))
	m2 := make([]byte, binary.BigEndian.Uint16(size[:]))
	_ = must(io.ReadFull(initConn, m2))
	_, _, _, err = hs.ReadMessage(nil, m2)
	mustNoErr(err)
	write(payload)
	if err := <-accepted; err != nil {
		panic(fmt.Sprintf("go-libp2p rejected the Noise handshake payload: %v", err))
	}
}
