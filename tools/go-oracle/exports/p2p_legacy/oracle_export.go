// Package legacy: this file is copied into go-zenon-v1's internal/p2p/legacy (in the exported,
// temporary tree only) so that gen_p2p.go can call the unexported wire and node database codecs.
package legacy

import (
	"github.com/0x3639/go-zenon-v1/internal/p2p"
	"github.com/0x3639/go-zenon-v1/internal/storage"
)

type (
	OracleEndpoint  = rpcEndpoint
	OraclePing      = pingPacket
	OraclePong      = pongPacket
	OracleFindNode  = findNodePacket
	OracleNeighbors = neighborsPacket
)

var (
	OracleEncodePing      = encodePingRLP
	OracleDecodePing      = decodePingRLP
	OracleEncodePong      = encodePongRLP
	OracleDecodePong      = decodePongRLP
	OracleEncodeFindNode  = encodeFindNodeRLP
	OracleDecodeFindNode  = decodeFindNodeRLP
	OracleEncodeNeighbors = encodeNeighborsRLP
	OracleDecodeNeighbors = decodeNeighborsRLP

	OracleEncodeEnode = encodeEnodeRLP
	OracleDecodeEnode = decodeEnodeRLP

	OracleMakeNodeKey  = makeNodeKey
	OracleSplitNodeKey = splitNodeKey
)

// OracleNodeDBKeys returns the version key and the per-node key suffixes of the node database.
func OracleNodeDBKeys() (version, discover, lastPing, lastPong, findFail []byte) {
	return nodeDBVersionKey, nodeDBDiscoverRoot, nodeDBLastPingSuffix, nodeDBLastPongSuffix, nodeDBFindFailSuffix
}

// OracleStoreInt64 writes v with the node database codec and returns the stored bytes and the
// value read back from them.
func OracleStoreInt64(id p2p.NodeID, suffix []byte, v int64) (raw []byte, got int64, err error) {
	engine := storage.NewMemEngine()
	defer func() { _ = engine.Close() }()
	key := makeNodeKey(id, suffix)
	batch := engine.NewBatch()
	defer func() { _ = batch.Close() }()
	if err := setInt64(batch, key, v); err != nil {
		return nil, 0, err
	}
	if err := batch.Commit(false); err != nil {
		return nil, 0, err
	}
	val, closer, err := engine.Get(key)
	if err != nil {
		return nil, 0, err
	}
	raw = append([]byte(nil), val...)
	if err := closer.Close(); err != nil {
		return nil, 0, err
	}
	return raw, (&NodeDB{engine: engine}).fetchInt64Locked(key), nil
}

// OracleMACSums returns the current sums of the egress and ingress MACs of c.
func OracleMACSums(c *RLPxConn) (egress, ingress [32]byte) {
	return c.outMAC.CloneSum(), c.inMAC.CloneSum()
}
