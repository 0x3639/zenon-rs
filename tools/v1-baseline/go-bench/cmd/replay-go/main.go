package main

import (
	"bufio"
	"encoding/binary"
	"flag"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"time"

	"github.com/inconshreveable/log15"

	"github.com/zenon-network/go-zenon/chain"
	cache "github.com/zenon-network/go-zenon/chain/cache/storage"
	"github.com/zenon-network/go-zenon/chain/genesis"
	g "github.com/zenon-network/go-zenon/chain/genesis/mock"
	"github.com/zenon-network/go-zenon/chain/nom"
	"github.com/zenon-network/go-zenon/chain/store"
	"github.com/zenon-network/go-zenon/common"
	"github.com/zenon-network/go-zenon/common/db"
	"github.com/zenon-network/go-zenon/common/types"
	"github.com/zenon-network/go-zenon/consensus"
	"github.com/zenon-network/go-zenon/protocol"
	"github.com/zenon-network/go-zenon/verifier"
	"github.com/zenon-network/go-zenon/vm"
)

func silenceLoggers() {
	h := log15.LvlFilterHandler(log15.LvlError, log15.StderrHandler)
	for _, l := range []common.Logger{
		common.ZenonLogger,
		common.ChainLogger,
		common.ConsensusLogger,
		common.SupervisorLogger,
		common.P2PLogger,
		common.PillarLogger,
		common.RPCLogger,
		common.WalletLogger,
		common.EmbeddedLogger,
		common.VmLogger,
		common.ProtocolLogger,
		common.FetcherLogger,
		common.DownloaderLogger,
	} {
		l.SetHandler(h)
	}
}

func loadArchive(path string) ([]*nom.DetailedMomentum, uint64, uint64, error) {
	f, err := os.Open(path)
	if err != nil {
		return nil, 0, 0, err
	}
	defer f.Close()
	br := bufio.NewReaderSize(f, 4*1024*1024)

	hdr := make([]byte, 40)
	if _, err := io.ReadFull(br, hdr); err != nil {
		return nil, 0, 0, err
	}
	if string(hdr[0:8]) != "ZNNA0001" {
		return nil, 0, 0, fmt.Errorf("bad magic: %q", string(hdr[0:8]))
	}
	startH := binary.LittleEndian.Uint64(hdr[8:16])
	endH := binary.LittleEndian.Uint64(hdr[16:24])
	momCount := binary.LittleEndian.Uint64(hdr[24:32])

	items := make([]*nom.DetailedMomentum, 0, momCount)
	var u32Buf [4]byte
	for i := uint64(0); i < momCount; i++ {
		if _, err := io.ReadFull(br, u32Buf[:]); err != nil {
			return nil, 0, 0, err
		}
		momLen := binary.LittleEndian.Uint32(u32Buf[:])
		momRaw := make([]byte, momLen)
		if _, err := io.ReadFull(br, momRaw); err != nil {
			return nil, 0, 0, err
		}
		m, err := nom.DeserializeMomentum(momRaw)
		if err != nil {
			return nil, 0, 0, err
		}
		if _, err := io.ReadFull(br, u32Buf[:]); err != nil {
			return nil, 0, 0, err
		}
		numBlocks := binary.LittleEndian.Uint32(u32Buf[:])
		blocks := make([]*nom.AccountBlock, numBlocks)
		for j := uint32(0); j < numBlocks; j++ {
			if _, err := io.ReadFull(br, u32Buf[:]); err != nil {
				return nil, 0, 0, err
			}
			blkLen := binary.LittleEndian.Uint32(u32Buf[:])
			blkRaw := make([]byte, blkLen)
			if _, err := io.ReadFull(br, blkRaw); err != nil {
				return nil, 0, 0, err
			}
			ab, err := nom.DeserializeAccountBlock(blkRaw)
			if err != nil {
				return nil, 0, 0, err
			}
			blocks[j] = ab
		}
		items = append(items, &nom.DetailedMomentum{
			Momentum:      m,
			AccountBlocks: blocks,
		})
	}
	return items, startH, endH, nil
}

func runReplay(label, archivePath string, genStore store.Genesis, batchSize int, splitHeight uint64, runDBMicro bool) {
	items, startH, endH, err := loadArchive(archivePath)
	if err != nil {
		fmt.Fprintf(os.Stderr, "[%s] loadArchive failed: %v\n", label, err)
		os.Exit(1)
	}
	if len(items) == 0 || items[0].Momentum.Height != 1 {
		fmt.Fprintf(os.Stderr, "[%s] archive must start at height 1\n", label)
		os.Exit(1)
	}
	if items[0].Momentum.Hash != genStore.GetGenesisMomentum().Hash {
		fmt.Fprintf(os.Stderr, "[%s] genesis hash mismatch: archive=%s local=%s\n",
			label, items[0].Momentum.Hash, genStore.GetGenesisMomentum().Hash)
		os.Exit(1)
	}

	tmpDir, err := os.MkdirTemp("", "zenon-go-replay-*")
	if err != nil {
		panic(err)
	}
	defer os.RemoveAll(tmpDir)

	nomDir := filepath.Join(tmpDir, "nom")
	consDir := filepath.Join(tmpDir, "consensus")
	chainMgr, err := db.NewLevelDBManager(nomDir)
	if err != nil {
		panic(err)
	}
	cacheMgr, err := cache.NewCacheDBManager(tmpDir)
	if err != nil {
		panic(err)
	}
	ch := chain.NewChain(chainMgr, cacheMgr, genStore)
	consDb, consLdb, err := db.NewLevelDB(consDir)
	if err != nil {
		panic(err)
	}
	cs := consensus.NewConsensus(consDb, ch, false)
	v := verifier.NewVerifier(ch, cs, vm.CanonicalBasePlasma)
	sup := vm.NewSupervisor(ch, cs)
	cb := protocol.NewChainBridge(ch, cs, v, sup)

	if err := ch.Init(); err != nil {
		panic(err)
	}
	if err := cs.Init(); err != nil {
		panic(err)
	}
	if err := ch.Start(); err != nil {
		panic(err)
	}
	if err := cs.Start(); err != nil {
		panic(err)
	}

	toReplay := items[1:]
	var totalBlocks uint64
	for _, dm := range toReplay {
		totalBlocks += uint64(len(dm.AccountBlocks))
	}

	tStart := time.Now()
	var tSplit time.Time
	var splitLastH, splitMoms, splitBlocks uint64
	var doneMoms, doneBlocks uint64

	for i := 0; i < len(toReplay); i += batchSize {
		j := i + batchSize
		if j > len(toReplay) {
			j = len(toReplay)
		}
		batch := toReplay[i:j]
		idx, err := cb.InsertChain(batch)
		if err != nil {
			fmt.Fprintf(os.Stderr, "[%s] InsertChain failed at batch[%d] height=%d: %v\n",
				label, idx, batch[min(idx, len(batch)-1)].Momentum.Height, err)
			os.Exit(1)
		}
		for _, dm := range batch {
			doneMoms++
			doneBlocks += uint64(len(dm.AccountBlocks))
		}
		lastH := batch[len(batch)-1].Momentum.Height
		if splitHeight > 0 && tSplit.IsZero() && lastH >= splitHeight {
			tSplit = time.Now()
			splitLastH = lastH
			splitMoms = doneMoms
			splitBlocks = doneBlocks
		}
	}
	elapsed := time.Since(tStart)

	frontier, err := ch.GetFrontierMomentumStore().GetFrontierMomentum()
	if err != nil {
		panic(err)
	}
	expectedTip := items[len(items)-1].Momentum.Hash
	if frontier.Height != endH || frontier.Hash != expectedTip {
		fmt.Fprintf(os.Stderr, "[%s] tip mismatch: got h=%d %s want h=%d %s\n",
			label, frontier.Height, frontier.Hash, endH, expectedTip)
		os.Exit(1)
	}

	usPerMom := float64(elapsed.Microseconds()) / float64(doneMoms)
	momPerSec := float64(doneMoms) / elapsed.Seconds()
	fmt.Printf("GO_REPLAY %-12s heights=%d..=%d moms=%d blocks=%d batch=%d elapsed=%.3fs rate=%.1f mom/s latency=%.1f us/mom tip=%s\n",
		label, startH+1, endH, doneMoms, totalBlocks, batchSize, elapsed.Seconds(), momPerSec, usPerMom, frontier.Hash)

	if !tSplit.IsZero() {
		d1 := tSplit.Sub(tStart)
		d2 := elapsed - d1
		m2 := doneMoms - splitMoms
		b2 := doneBlocks - splitBlocks
		fmt.Printf("  segment_1 (2..=%d):      moms=%d blocks=%d elapsed=%.3fs rate=%.1f mom/s latency=%.1f us/mom\n",
			splitLastH, splitMoms, splitBlocks, d1.Seconds(), float64(splitMoms)/d1.Seconds(), float64(d1.Microseconds())/float64(splitMoms))
		fmt.Printf("  segment_2 (%d..=%d): moms=%d blocks=%d elapsed=%.3fs rate=%.1f mom/s latency=%.1f us/mom\n",
			splitLastH+1, endH, m2, b2, d2.Seconds(), float64(m2)/d2.Seconds(), float64(d2.Microseconds())/float64(m2))
	}

	if runDBMicro {
		ms := ch.GetFrontierMomentumStore()
		const N1 = 50000
		t0 := time.Now()
		for i := 0; i < N1; i++ {
			h := uint64(1 + (i*997)%int(endH))
			m, err := ms.GetMomentumByHeight(h)
			if err != nil || m == nil {
				panic(err)
			}
		}
		dGetMom := time.Since(t0)

		acctStore := ms.GetAccountStore(types.PillarContract)
		const N2 = 50000
		t0 = time.Now()
		for i := 0; i < N2; i++ {
			bal, err := acctStore.GetBalance(types.ZnnTokenStandard)
			if err != nil || bal == nil {
				panic(err)
			}
		}
		dGetBal := time.Since(t0)

		const N3 = 10000
		t0 = time.Now()
		for i := 0; i < N3; i++ {
			_, err := ms.GetAllDefinedSporks()
			if err != nil {
				panic(err)
			}
		}
		dSpork := time.Since(t0)

		m1, _ := ms.GetMomentumByHeight(1)
		span := frontier.TimestampUnix - m1.TimestampUnix
		const N4 = 2000
		t0 = time.Now()
		for i := 0; i < N4; i++ {
			ts := time.Unix(int64(m1.TimestampUnix+uint64(i)*span/uint64(N4+1)+5), 0)
			m, err := ms.GetMomentumBeforeTime(&ts)
			if err != nil || m == nil {
				panic(fmt.Errorf("GetMomentumBeforeTime failed: %v", err))
			}
		}
		dBefore := time.Since(t0)

		fmt.Printf("GO_DB_MICRO %-10s (h=%d): GetMomentumByHeight=%.1f ns/op | GetBalance=%.1f ns/op | GetAllDefinedSporks=%.1f ns/op | GetMomentumBeforeTime=%.1f ns/op\n",
			label, endH,
			float64(dGetMom.Nanoseconds())/float64(N1),
			float64(dGetBal.Nanoseconds())/float64(N2),
			float64(dSpork.Nanoseconds())/float64(N3),
			float64(dBefore.Nanoseconds())/float64(N4))
	}

	_ = cs.Stop()
	_ = ch.Stop()
	_ = consLdb.Close()
}

func main() {
	baseDir := os.Getenv("ZENON_BASELINE_DIR")
	if baseDir == "" {
		baseDir = "test/.scratch/v1-baseline"
	}
	alphaPath := flag.String("alphanet", filepath.Join(baseDir, "alphanet_archive.bin"), "Alphanet archive path")
	densePath := flag.String("dense", filepath.Join(baseDir, "dense_stress_archive.bin"), "Dense stress archive path")
	batchSize := flag.Int("batch", 100, "InsertChain batch size")
	flag.Parse()

	silenceLoggers()

	mockGen := genesis.NewGenesis(g.EmbeddedGenesis)
	runReplay("tier2b_dense", *densePath, mockGen, *batchSize, 0, true)

	alphaGen, err := genesis.MakeEmbeddedGenesisConfig()
	if err != nil {
		panic(err)
	}
	runReplay("tier2a_alpha", *alphaPath, alphaGen, *batchSize, 10000, true)
}
