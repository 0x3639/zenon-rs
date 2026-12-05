//go:build p2p_oracle_overlay

package main

import (
	"bytes"
	"crypto/ecdsa"
	"encoding/binary"
	"fmt"
	"math"
	"net"

	ecrypto "github.com/ethereum/go-ethereum/crypto"
	"github.com/ethereum/go-ethereum/rlp"
	"golang.org/x/crypto/sha3"

	"github.com/zenon-network/go-zenon/p2p"
	"github.com/zenon-network/go-zenon/p2p/discover"
	"github.com/zenon-network/go-zenon/p2p/legacy"
	plibp2p "github.com/zenon-network/go-zenon/p2p/libp2p"
)

func init() {
	p2pHelperRunner = runP2PHelper
}

// detSHA3Rand provides an infinite deterministic byte stream driven by SHA3-256(seed || counter).
// It ignores 1-byte probes from Go's internal randutil.MaybeReadByte so Go 1.26/1.27
// ecdsa.GenerateKey stays 100% reproducible under GODEBUG=cryptocustomrand=1.
type detSHA3Rand struct {
	seed    []byte
	counter uint64
	buf     []byte
}

func newDetSHA3Rand(label string) *detSHA3Rand {
	return &detSHA3Rand{seed: []byte(label)}
}

func (d *detSHA3Rand) Read(p []byte) (int, error) {
	if len(p) == 1 {
		p[0] = 0x55
		return 1, nil
	}
	written := 0
	for written < len(p) {
		if len(d.buf) == 0 {
			h := sha3.New256()
			h.Write(d.seed)
			var ctr [8]byte
			binary.BigEndian.PutUint64(ctr[:], d.counter)
			h.Write(ctr[:])
			d.counter++
			d.buf = h.Sum(nil)
		}
		n := copy(p[written:], d.buf)
		d.buf = d.buf[n:]
		written += n
	}
	return written, nil
}

func mustECDSAFixed(seed32 []byte) *ecdsa.PrivateKey {
	priv, err := ecrypto.ToECDSA(seed32)
	if err != nil {
		panic(fmt.Sprintf("ToECDSA: %v", err))
	}
	return priv
}

func pad32Bytes(b []byte) []byte {
	out := make([]byte, 32)
	copy(out[32-len(b):], b)
	return out
}

func runP2PHelper() *P2PVectors {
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

	// Deterministic secp256k1 keys
	seedA := sha3.Sum256([]byte("zenon-p2p-oracle-key-a"))
	seedB := sha3.Sum256([]byte("zenon-p2p-oracle-key-b"))
	seedC := sha3.Sum256([]byte("zenon-p2p-oracle-key-c"))
	privA := mustECDSAFixed(seedA[:])
	privB := mustECDSAFixed(seedB[:])
	privC := mustECDSAFixed(seedC[:])
	idA := discover.PubkeyID(&privA.PublicKey)
	idB := discover.PubkeyID(&privB.PublicKey)
	idC := discover.PubkeyID(&privC.PublicKey)

	// 1. Raw discv4 packets (ping, pong, findnode, neighbors)
	epV4From := discover.OracleEndpoint{IP: net.IPv4(127, 0, 0, 1).To4(), UDP: 35995, TCP: 35995}
	epV4To := discover.OracleEndpoint{IP: net.IPv4(192, 0, 2, 10).To4(), UDP: 35995, TCP: 35996}
	epV6From := discover.OracleEndpoint{IP: net.ParseIP("::1").To16(), UDP: 35995, TCP: 35995}
	epV6To := discover.OracleEndpoint{IP: net.ParseIP("2001:db8::1").To16(), UDP: 35995, TCP: 35995}

	makeEP := func(ep *discover.OracleEndpoint) *DiscV4EndpointVector {
		if ep == nil {
			return nil
		}
		return &DiscV4EndpointVector{
			IPHex: toHex(ep.IP),
			IPStr: ep.IP.String(),
			UDP:   ep.UDP,
			TCP:   ep.TCP,
		}
	}

	addDiscV4 := func(name, kind string, raw []byte) []byte {
		dec, err := discover.OracleDecodePacket(raw)
		if err != nil {
			panic(fmt.Sprintf("OracleDecodePacket %s: %v", name, err))
		}
		if dec.FromID != idA {
			panic(fmt.Sprintf("discv4 signer mismatch on %s", name))
		}
		v := DiscV4PacketVector{
			Name:               name,
			PacketType:         dec.PacketType,
			PacketKind:         kind,
			SignerPrivKeyHex:   toHex(seedA[:]),
			SignerNodeIDHex:    toHex(idA[:]),
			RawPacketHex:       toHex(raw),
			MACHex:             toHex(raw[:32]),
			SigHex:             toHex(raw[32:97]),
			RLPPayloadHex:      toHex(raw[98:]),
			RecoveredNodeIDHex: toHex(dec.FromID[:]),
			DecodedMACHex:      toHex(dec.MAC),
			Nodes:              []DiscV4NodeVector{},
			Expiration:         dec.Expiration,
		}
		switch kind {
		case "ping":
			ver := dec.Version
			v.Version = &ver
			v.From = makeEP(dec.From)
			v.To = makeEP(dec.To)
		case "pong":
			v.To = makeEP(dec.To)
			v.ReplyTokHex = toHex(dec.ReplyTok)
		case "findnode":
			v.TargetHex = toHex(dec.Target[:])
		case "neighbors":
			for _, rn := range dec.Nodes {
				v.Nodes = append(v.Nodes, DiscV4NodeVector{
					IPHex:     toHex(rn.IP),
					IPStr:     rn.IP.String(),
					UDP:       rn.UDP,
					TCP:       rn.TCP,
					NodeIDHex: toHex(rn.ID[:]),
				})
			}
		}
		out.DiscV4Packets = append(out.DiscV4Packets, v)
		return dec.MAC
	}

	pingV4Raw, err := discover.OracleEncodePing(privA, discover.Version, epV4From, epV4To, 1700000020)
	if err != nil {
		panic(err)
	}
	pingV4MAC := addDiscV4("ping_ipv4", "ping", pingV4Raw)

	pingV6Raw, err := discover.OracleEncodePing(privA, discover.Version, epV6From, epV6To, 1700000021)
	if err != nil {
		panic(err)
	}
	addDiscV4("ping_ipv6", "ping", pingV6Raw)

	pongV4Raw, err := discover.OracleEncodePong(privA, epV4To, pingV4MAC, 1700000025)
	if err != nil {
		panic(err)
	}
	addDiscV4("pong_ipv4", "pong", pongV4Raw)

	findnodeRaw, err := discover.OracleEncodeFindnode(privA, idB, 1700000030)
	if err != nil {
		panic(err)
	}
	addDiscV4("findnode", "findnode", findnodeRaw)

	neighborsTwoRaw, err := discover.OracleEncodeNeighbors(privA, []discover.OracleRPCNode{
		{IP: net.IPv4(192, 0, 2, 10).To4(), UDP: 35995, TCP: 35995, ID: idB},
		{IP: net.ParseIP("2001:db8::2").To16(), UDP: 35997, TCP: 35998, ID: idC},
	}, 1700000035)
	if err != nil {
		panic(err)
	}
	addDiscV4("neighbors_two_nodes", "neighbors", neighborsTwoRaw)

	neighborsEmptyRaw, err := discover.OracleEncodeNeighbors(privA, []discover.OracleRPCNode{}, 1700000036)
	if err != nil {
		panic(err)
	}
	addDiscV4("neighbors_empty", "neighbors", neighborsEmptyRaw)

	// 2a. protoHandshake RLP encodings via real p2p/legacy protoHandshake
	hsSpecs := []struct {
		name string
		hs   legacy.OracleProtoHandshake
	}{
		{
			"standard_znn_61",
			legacy.OracleProtoHandshake{
				Version:    4,
				Name:       "zenon/v0.0.10",
				Caps:       []p2p.Cap{{Name: "znn", Version: 61}},
				ListenPort: 35995,
				ID:         idA,
			},
		},
		{
			"zero_listen_port_multi_cap",
			legacy.OracleProtoHandshake{
				Version:    4,
				Name:       "znn-node",
				Caps:       []p2p.Cap{{Name: "eth", Version: 66}, {Name: "znn", Version: 61}},
				ListenPort: 0,
				ID:         idB,
			},
		},
		{
			"empty_caps_and_name",
			legacy.OracleProtoHandshake{
				Version:    4,
				Name:       "",
				Caps:       []p2p.Cap{},
				ListenPort: 0,
				ID:         idA,
			},
		},
	}
	for _, s := range hsSpecs {
		raw, err := legacy.OracleEncodeProtoHandshake(s.hs)
		if err != nil {
			panic(err)
		}
		rt, err := legacy.OracleDecodeProtoHandshake(raw)
		if err != nil || rt.Version != s.hs.Version || rt.Name != s.hs.Name || rt.ListenPort != s.hs.ListenPort || rt.ID != s.hs.ID || len(rt.Caps) != len(s.hs.Caps) {
			panic(fmt.Sprintf("protoHandshake roundtrip mismatch on %s: %v", s.name, err))
		}
		caps := make([]P2PCapVector, len(s.hs.Caps))
		for i, c := range s.hs.Caps {
			caps[i] = P2PCapVector{Name: c.Name, Version: c.Version}
		}
		out.ProtoHandshakes = append(out.ProtoHandshakes, ProtoHandshakeVector{
			Name:       s.name,
			Version:    s.hs.Version,
			ClientName: s.hs.Name,
			Caps:       caps,
			ListenPort: s.hs.ListenPort,
			IDHex:      toHex(s.hs.ID[:]),
			RLPHex:     toHex(raw),
		})
	}

	// 2b. [1]DiscReason RLP encodings + lenient vs strict decode edge cases
	reasonList := []p2p.DiscReason{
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
	}
	for _, r := range reasonList {
		raw, err := rlp.EncodeToBytes([1]p2p.DiscReason{r})
		if err != nil {
			panic(err)
		}
		var dec [1]p2p.DiscReason
		if err := rlp.DecodeBytes(raw, &dec); err != nil || dec[0] != r {
			panic(fmt.Sprintf("DiscReason roundtrip failed for %d: %v", r, err))
		}
		out.DiscReasons = append(out.DiscReasons, DiscReasonVector{
			Code:   uint(r),
			Name:   r.String(),
			RLPHex: toHex(raw),
		})
	}

	for _, dc := range []struct {
		name string
		hex  string
	}{
		{"valid_disc_requested", "c180"},
		{"valid_disc_quitting", "c108"},
		{"extra_list_element_c20304", "c20304"},
		{"trailing_byte_c10300", "c10300"},
		{"empty_list_c0", "c0"},
		{"truncated_list_c203", "c203"},
		{"non_list_03", "03"},
		{"empty_bytes", ""},
	} {
		raw := mustHex(dc.hex)
		var rBytes [1]p2p.DiscReason
		errBytes := rlp.DecodeBytes(raw, &rBytes)
		var rReader [1]p2p.DiscReason
		errReader := rlp.Decode(bytes.NewReader(raw), &rReader)
		out.DiscReasonDecodes = append(out.DiscReasonDecodes, DiscReasonDecodeCase{
			Name:               dc.name,
			InputHex:           dc.hex,
			DecodeBytesReason:  uint(rBytes[0]),
			DecodeBytesError:   errStr(errBytes),
			DecodeReaderReason: uint(rReader[0]),
			DecodeReaderError:  errStr(errReader),
		})
	}

	// 2c. Node RLP encodings via real discover.Node & discover.ParseNode
	nodeSpecs := []struct {
		name string
		node *discover.Node
	}{
		{"ipv4_same_ports", discover.OracleNewNode(idA, net.IPv4(192, 0, 2, 10), 35995, 35995)},
		{"ipv4_diff_ports", discover.OracleNewNode(idB, net.IPv4(10, 3, 58, 6), 30301, 30303)},
		{"ipv6_loopback", discover.OracleNewNode(idA, net.ParseIP("::1"), 35995, 35995)},
		{"ipv6_global_diff_ports", discover.OracleNewNode(idC, net.ParseIP("2001:db8::42"), 35996, 35995)},
		{"zero_ip_and_ports", discover.OracleNewNode(idA, nil, 0, 0)},
	}
	for _, ns := range nodeSpecs {
		raw, err := rlp.EncodeToBytes(ns.node)
		if err != nil {
			panic(err)
		}
		var dec discover.Node
		if err := rlp.DecodeBytes(raw, &dec); err != nil {
			panic(fmt.Sprintf("Node RLP roundtrip failed on %s: %v", ns.name, err))
		}
		if dec.ID != ns.node.ID || dec.UDP != ns.node.UDP || dec.TCP != ns.node.TCP || !bytes.Equal(dec.IP, ns.node.IP) {
			panic(fmt.Sprintf("Node RLP field mismatch on %s", ns.name))
		}
		ipStr := ""
		if ns.node.IP != nil {
			ipStr = ns.node.IP.String()
		}
		enodeStr := ns.node.String()
		if ns.node.IP != nil {
			parsed, err := discover.ParseNode(enodeStr)
			if err != nil || parsed.ID != ns.node.ID || parsed.UDP != ns.node.UDP || parsed.TCP != ns.node.TCP {
				panic(fmt.Sprintf("ParseNode roundtrip mismatch on %s: %v", ns.name, err))
			}
		}
		out.NodeRLPCases = append(out.NodeRLPCases, NodeRLPVector{
			Name:     ns.name,
			IPHex:    toHex(ns.node.IP),
			IPStr:    ipStr,
			UDP:      ns.node.UDP,
			TCP:      ns.node.TCP,
			IDHex:    toHex(ns.node.ID[:]),
			EnodeURL: enodeStr,
			RLPHex:   toHex(raw),
		})
	}

	// 3. discover/database.go makeKey & zigzag signed varints
	var nilID discover.NodeID
	for _, ks := range []struct {
		name  string
		id    discover.NodeID
		field string
	}{
		{"nil_id_version", nilID, "version"},
		{"node_discover_root", idA, ":discover"},
		{"node_discover_lastping", idA, ":discover:lastping"},
		{"node_discover_lastpong", idA, ":discover:lastpong"},
		{"node_discover_findfail", idA, ":discover:findfail"},
		{"node_empty_field", idA, ""},
	} {
		key := discover.OracleMakeKey(ks.id, ks.field)
		splitID, splitField := discover.OracleSplitKey(key)
		if splitID != ks.id || splitField != ks.field {
			panic(fmt.Sprintf("splitKey mismatch on %s", ks.name))
		}
		out.NodeDBKeys = append(out.NodeDBKeys, NodeDBKeyVector{
			Name:           ks.name,
			NodeIDHex:      toHex(ks.id[:]),
			Field:          ks.field,
			KeyHex:         toHex(key),
			SplitNodeIDHex: toHex(splitID[:]),
			SplitField:     splitField,
		})
	}

	for _, vs := range []struct {
		name string
		val  int64
	}{
		{"zero", 0},
		{"one", 1},
		{"neg_one", -1},
		{"two", 2},
		{"neg_two", -2},
		{"version_4", discover.Version},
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
		raw, got, err := discover.OracleStoreFetchInt64(idA, ":varint:"+vs.name, vs.val)
		if err != nil || got != vs.val {
			panic(fmt.Sprintf("OracleStoreFetchInt64 %s: got=%d err=%v", vs.name, got, err))
		}
		out.NodeDBVarints = append(out.NodeDBVarints, NodeDBVarintVector{
			Name:           vs.name,
			Value:          vs.val,
			VarintHex:      toHex(raw),
			RoundtripValue: got,
		})
	}

	// 4. NodeID <-> PeerID pairs via real p2p/libp2p PeerIDFromECDSA & nodeIDFromPeerID
	var shortPrivSeed [32]byte
	shortPrivSeed[31] = 1 // scalar = 1 (len(D.Bytes()) == 1 < 32, tests left-padding!)
	var shortXKey *ecdsa.PrivateKey
	var shortXSeed [32]byte
	for i := uint32(1); i <= 100000; i++ {
		binary.BigEndian.PutUint32(shortXSeed[28:], i)
		k, err := ecrypto.ToECDSA(shortXSeed[:])
		if err == nil && len(k.PublicKey.X.Bytes()) < 32 {
			shortXKey = k
			break
		}
	}
	if shortXKey == nil {
		panic("failed to find short-X keypair")
	}

	for _, kp := range []struct {
		name string
		priv *ecdsa.PrivateKey
	}{
		{"key_a", privA},
		{"key_b", privB},
		{"key_scalar_1_padded_priv", mustECDSAFixed(shortPrivSeed[:])},
		{"key_leading_zero_x_coord", shortXKey},
	} {
		pid, err := plibp2p.PeerIDFromECDSA(kp.priv)
		if err != nil {
			panic(fmt.Sprintf("PeerIDFromECDSA %s: %v", kp.name, err))
		}
		nid := plibp2p.PubkeyToNodeID(&kp.priv.PublicKey)
		rtNid, err := plibp2p.OracleNodeIDFromPeerID(pid)
		if err != nil || rtNid != nid {
			panic(fmt.Sprintf("nodeIDFromPeerID roundtrip mismatch on %s: %v", kp.name, err))
		}
		out.NodeIDPeerIDPairs = append(out.NodeIDPeerIDPairs, NodeIDPeerIDVector{
			Name:                  kp.name,
			PrivKeyHex:            toHex(pad32Bytes(kp.priv.D.Bytes())),
			CompressedPubKeyHex:   toHex(ecrypto.CompressPubkey(&kp.priv.PublicKey)),
			UncompressedPubKeyHex: toHex(ecrypto.FromECDSAPub(&kp.priv.PublicKey)),
			NodeIDHex:             toHex(nid[:]),
			PeerID:                pid.String(),
			PeerIDBytesHex:        toHex([]byte(pid)),
			RoundtripNodeIDHex:    toHex(rtNid[:]),
		})
	}

	// 5. Full deterministic RLPx transcript against real go-zenon/dev p2p/legacy
	hsInitRLP := mustHex(out.ProtoHandshakes[0].RLPHex)
	hsRespRLP := mustHex(out.ProtoHandshakes[1].RLPHex)
	pingEmptyRLP, _ := rlp.EncodeToBytes([]interface{}{})
	pongEmptyRLP, _ := rlp.EncodeToBytes([]interface{}{})
	multiBlockPayload, _ := rlp.EncodeToBytes([]interface{}{
		uint64(1),
		bytes.Repeat([]byte{0xde, 0xad, 0xbe, 0xef}, 10), // 40 bytes -> multi-AES-block frame with non-zero padding!
		"zenon-rlpx-parity",
	})
	exactBlockBytes := make([]byte, 30)
	for i := range exactBlockBytes {
		exactBlockBytes[i] = byte(0x10 + i)
	}
	exactBlockPayload, _ := rlp.EncodeToBytes(exactBlockBytes) // 0x9e + 30B = 31B -> code(1B) + 31B = 32B exact 2 AES blocks (0 padding!)
	discQuittingRLP, _ := rlp.EncodeToBytes([1]p2p.DiscReason{p2p.DiscQuitting})

	frameSpecs := []legacy.OracleRLPxFrameSpec{
		{Name: "init_proto_handshake", Direction: "init_to_resp", Code: 0x00, Payload: hsInitRLP},
		{Name: "resp_proto_handshake", Direction: "resp_to_init", Code: 0x00, Payload: hsRespRLP},
		{Name: "init_ping", Direction: "init_to_resp", Code: 0x02, Payload: pingEmptyRLP},
		{Name: "resp_pong", Direction: "resp_to_init", Code: 0x03, Payload: pongEmptyRLP},
		{Name: "init_subproto_multiblock", Direction: "init_to_resp", Code: 0x10, Payload: multiBlockPayload},
		{Name: "resp_subproto_exact_block", Direction: "resp_to_init", Code: 0x11, Payload: exactBlockPayload},
		{Name: "resp_disc_quitting", Direction: "resp_to_init", Code: 0x01, Payload: discQuittingRLP},
	}

	tr, err := legacy.OracleRunRLPxTranscript(newDetSHA3Rand("zenon-rlpx-deterministic-stream-v1"), privA, privB, frameSpecs)
	if err != nil {
		panic(fmt.Sprintf("OracleRunRLPxTranscript: %v", err))
	}

	frames := make([]RLPxFrameVector, len(tr.Frames))
	for i, f := range tr.Frames {
		if len(f.WireBytes) < 48 {
			panic(fmt.Sprintf("frame %s wire too short: %d", f.Name, len(f.WireBytes)))
		}
		frames[i] = RLPxFrameVector{
			Name:                f.Name,
			Direction:           f.Direction,
			Code:                f.Code,
			PayloadRLPHex:       toHex(f.Payload),
			WireBytesHex:        toHex(f.WireBytes),
			HeaderCiphertextHex: toHex(f.WireBytes[:16]),
			HeaderMACHex:        toHex(f.WireBytes[16:32]),
			BodyCiphertextHex:   toHex(f.WireBytes[32 : len(f.WireBytes)-16]),
			FrameMACHex:         toHex(f.WireBytes[len(f.WireBytes)-16:]),
			PostEgressMACSumHex: toHex(f.PostEgressSum),
		}
	}

	out.RLPxTranscript = RLPxTranscriptVector{
		InitiatorStaticPrivKeyHex:    toHex(seedA[:]),
		InitiatorNodeIDHex:           toHex(idA[:]),
		ResponderStaticPrivKeyHex:    toHex(seedB[:]),
		ResponderNodeIDHex:           toHex(idB[:]),
		InitiatorEphemeralPrivKeyHex: toHex(tr.InitEphemPriv),
		InitiatorEphemeralPubKeyHex:  toHex(tr.InitEphemPub),
		InitiatorNonceHex:            toHex(tr.InitNonce),
		ResponderEphemeralPrivKeyHex: toHex(tr.RespEphemPriv),
		ResponderEphemeralPubKeyHex:  toHex(tr.RespEphemPub),
		ResponderNonceHex:            toHex(tr.RespNonce),
		AuthPlaintextHex:             toHex(tr.AuthPlaintext),
		AuthPacketHex:                toHex(tr.AuthPacket),
		AuthRespPlaintextHex:         toHex(tr.AuthRespPlaintext),
		AuthRespPacketHex:            toHex(tr.AuthRespPacket),
		Secrets: RLPxSecretsVector{
			ECDHESecretHex:                toHex(tr.ECDHESecret),
			AESSecretHex:                  toHex(tr.AESSecret),
			MACSecretHex:                  toHex(tr.MACSecret),
			TokenHex:                      toHex(tr.Token),
			InitiatorEgressMACInitialHex:  toHex(tr.InitEgressMACInitial),
			InitiatorIngressMACInitialHex: toHex(tr.InitIngressMACInitial),
			ResponderEgressMACInitialHex:  toHex(tr.RespEgressMACInitial),
			ResponderIngressMACInitialHex: toHex(tr.RespIngressMACInitial),
		},
		Frames: frames,
	}

	// 6. Post-Libp2pSpork wire encodings from the real go-libp2p / go-libp2p-kad-dht code
	//    (run inside go-zenon's p2p/libp2p package, which requires those modules).
	out.Libp2pWire = libp2pWireVectors(plibp2p.OracleLibp2pWire(newDetSHA3Rand("zenon-p2p-a-libp2p-wire-v1")))

	return out
}

func libp2pWireVectors(w plibp2p.OracleWire) Libp2pWireVectors {
	var out Libp2pWireVectors
	for _, n := range w.Noise {
		out.NoisePayloads = append(out.NoisePayloads, NoisePayloadVector{
			Name:           n.Name,
			KeyType:        n.KeyType,
			PrivateKeyHex:  toHex(n.PrivRaw),
			PublicKeyPBHex: toHex(n.PubPB),
			PeerID:         n.PeerID,
			StaticPubHex:   toHex(n.StaticPub),
			PayloadPBHex:   toHex(n.Payload),
			IdentitySigHex: toHex(n.Sig),
		})
	}
	for _, k := range w.Kad {
		var closer []KadPeerVector
		for _, c := range k.Closer {
			var addrs []string
			for _, a := range c.Addrs {
				addrs = append(addrs, toHex(a))
			}
			closer = append(closer, KadPeerVector{PeerID: c.PeerID, AddrsHex: addrs, Connection: c.Connection})
		}
		out.KadMessages = append(out.KadMessages, KadMessageVector{
			Name:        k.Name,
			MsgType:     k.MsgType,
			KeyHex:      toHex(k.Key),
			CloserPeers: closer,
			PBHex:       toHex(k.PB),
		})
	}
	var listen []string
	for _, a := range w.Identify.ListenAddrs {
		listen = append(listen, toHex(a))
	}
	out.Identify = IdentifyVector{
		ProtocolVersion: w.Identify.ProtocolVersion,
		AgentVersion:    w.Identify.AgentVersion,
		PublicKeyPBHex:  toHex(w.Identify.PubPB),
		ListenAddrsHex:  listen,
		ObservedAddrHex: toHex(w.Identify.Observed),
		Protocols:       w.Identify.Protocols,
		PBHex:           toHex(w.Identify.PB),
	}
	return out
}
