package main

import (
	"bufio"
	"crypto/sha256"
	"encoding/binary"
	"encoding/hex"
	"flag"
	"fmt"
	"io"
	"math/big"
	"os"
	"path/filepath"
	"time"

	g "github.com/zenon-network/go-zenon/chain/genesis/mock"
	"github.com/zenon-network/go-zenon/chain/nom"
	"github.com/zenon-network/go-zenon/common/types"
	"github.com/zenon-network/go-zenon/vm/constants"
	"github.com/zenon-network/go-zenon/vm/embedded/definition"
	"github.com/zenon-network/go-zenon/zenon/mock"
)

type cliT struct {
	root string
	n    int
}

func (c *cliT) Fatalf(format string, args ...interface{}) {
	panic(fmt.Sprintf(format, args...))
}

func (c *cliT) TempDir() string {
	c.n++
	dir := filepath.Join(c.root, fmt.Sprintf("d%d", c.n))
	if err := os.MkdirAll(dir, 0755); err != nil {
		panic(err)
	}
	return dir
}

func fileSHA256(path string) (string, int64, error) {
	f, err := os.Open(path)
	if err != nil {
		return "", 0, err
	}
	defer f.Close()
	h := sha256.New()
	n, err := io.Copy(h, f)
	if err != nil {
		return "", 0, err
	}
	return hex.EncodeToString(h.Sum(nil)), n, nil
}

func main() {
	defaultOut := filepath.Join("test/.scratch/v1-baseline", "dense_stress_archive.bin")
	if envDir := os.Getenv("ZENON_BASELINE_DIR"); envDir != "" {
		defaultOut = filepath.Join(envDir, "dense_stress_archive.bin")
	}
	outPath := flag.String("out", defaultOut, "output archive path")
	count := flag.Int("count", 1000, "number of post-genesis dense momentums to produce")
	flag.Parse()

	if err := os.MkdirAll(filepath.Dir(*outPath), 0755); err != nil {
		panic(err)
	}

	t0 := time.Now()
	tmpRoot, err := os.MkdirTemp("", "zenon-gen-dense-*")
	if err != nil {
		panic(err)
	}
	defer os.RemoveAll(tmpRoot)

	t := &cliT{root: tmpRoot}
	z := mock.NewMockZenon(t)
	defer z.Stop()

	fuseData, err := definition.ABIPlasma.PackMethod(definition.FuseMethodName, g.User4.Address)
	if err != nil {
		panic(err)
	}
	stakeData, err := definition.ABIStake.PackMethod(definition.StakeMethodName, int64(constants.StakeTimeMinSec))
	if err != nil {
		panic(err)
	}

	var prevSends [3]*nom.AccountBlock
	for i := 0; i < *count; i++ {
		s0 := z.InsertSendBlock(&nom.AccountBlock{
			Address:       g.Pillar4.Address,
			ToAddress:     g.User1.Address,
			TokenStandard: types.ZnnTokenStandard,
			Amount:        big.NewInt(100),
		}, nil, mock.SkipVmChanges)
		s1 := z.InsertSendBlock(&nom.AccountBlock{
			Address:       g.Pillar5.Address,
			ToAddress:     g.User2.Address,
			TokenStandard: types.QsrTokenStandard,
			Amount:        big.NewInt(100),
		}, nil, mock.SkipVmChanges)
		s2 := z.InsertSendBlock(&nom.AccountBlock{
			Address:       g.Pillar6.Address,
			ToAddress:     g.User3.Address,
			TokenStandard: types.ZnnTokenStandard,
			Amount:        big.NewInt(100),
		}, nil, mock.SkipVmChanges)

		if i > 0 {
			for k := 0; k < 3; k++ {
				z.InsertReceiveBlock(prevSends[k].Header(), nil, nil, mock.SkipVmChanges)
			}
		}

		z.InsertSendBlock(&nom.AccountBlock{
			Address:       g.Pillar7.Address,
			ToAddress:     types.PlasmaContract,
			TokenStandard: types.QsrTokenStandard,
			Amount:        new(big.Int).Set(constants.FuseMinAmount),
			Data:          fuseData,
		}, nil, mock.SkipVmChanges)
		z.InsertSendBlock(&nom.AccountBlock{
			Address:       g.Pillar8.Address,
			ToAddress:     types.StakeContract,
			TokenStandard: types.ZnnTokenStandard,
			Amount:        new(big.Int).Set(constants.StakeMinAmount),
			Data:          stakeData,
		}, nil, mock.SkipVmChanges)

		prevSends[0] = s0
		prevSends[1] = s1
		prevSends[2] = s2

		z.InsertNewMomentum()
	}

	ms := z.Chain().GetFrontierMomentumStore()
	endH := uint64(1 + *count)
	f, err := os.Create(*outPath)
	if err != nil {
		panic(err)
	}
	defer f.Close()
	bw := bufio.NewWriterSize(f, 4*1024*1024)

	hdr := make([]byte, 40)
	copy(hdr[0:8], "ZNNA0001")
	binary.LittleEndian.PutUint64(hdr[8:16], 1)
	binary.LittleEndian.PutUint64(hdr[16:24], endH)
	if _, err := bw.Write(hdr); err != nil {
		panic(err)
	}

	var momCount, totalBlocks, steadyCount, steadyBlocks uint64
	var minBlocks, maxBlocks uint64 = 1<<63 - 1, 0
	var startHash, tipHash types.Hash
	var lenBuf [4]byte

	for h := uint64(1); h <= endH; h++ {
		m, err := ms.GetMomentumByHeight(h)
		if err != nil || m == nil {
			panic(fmt.Sprintf("missing momentum at h=%d: %v", h, err))
		}
		if h == 1 {
			startHash = m.Hash
		}
		tipHash = m.Hash
		momRaw, err := m.Serialize()
		if err != nil {
			panic(err)
		}
		binary.LittleEndian.PutUint32(lenBuf[:], uint32(len(momRaw)))
		if _, err := bw.Write(lenBuf[:]); err != nil {
			panic(err)
		}
		if _, err := bw.Write(momRaw); err != nil {
			panic(err)
		}

		numBlocks := uint32(len(m.Content))
		if h == 1 {
			numBlocks = 0
		}
		binary.LittleEndian.PutUint32(lenBuf[:], numBlocks)
		if _, err := bw.Write(lenBuf[:]); err != nil {
			panic(err)
		}
		if numBlocks > 0 {
			dm, err := ms.PrefetchMomentum(m)
			if err != nil {
				panic(err)
			}
			for _, ab := range dm.AccountBlocks {
				blkRaw, err := ab.Serialize()
				if err != nil {
					panic(err)
				}
				binary.LittleEndian.PutUint32(lenBuf[:], uint32(len(blkRaw)))
				if _, err := bw.Write(lenBuf[:]); err != nil {
					panic(err)
				}
				if _, err := bw.Write(blkRaw); err != nil {
					panic(err)
				}
				totalBlocks++
			}
			c := uint64(numBlocks)
			if h >= 3 {
				steadyCount++
				steadyBlocks += c
				if c < minBlocks {
					minBlocks = c
				}
				if c > maxBlocks {
					maxBlocks = c
				}
			}
		}
		momCount++
	}

	if err := bw.Flush(); err != nil {
		panic(err)
	}
	binary.LittleEndian.PutUint64(hdr[24:32], momCount)
	binary.LittleEndian.PutUint64(hdr[32:40], totalBlocks)
	if _, err := f.WriteAt(hdr, 0); err != nil {
		panic(err)
	}
	if err := f.Close(); err != nil {
		panic(err)
	}
	sum, sz, err := fileSHA256(*outPath)
	if err != nil {
		panic(err)
	}
	fmt.Printf("DENSE_ARCHIVE %s: heights=1..=%d moms=%d post_gen_blocks=%d steady_avg=%.2f (min=%d max=%d) start_hash=%s tip_hash=%s size=%d sha256=%s time=%v\n",
		*outPath, endH, momCount, totalBlocks, float64(steadyBlocks)/float64(max(1, steadyCount)), minBlocks, maxBlocks, startHash, tipHash, sz, sum, time.Since(t0))
}
