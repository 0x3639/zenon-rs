package main

import (
	"bufio"
	"crypto/sha256"
	"encoding/binary"
	"encoding/hex"
	"encoding/json"
	"flag"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"sort"
	"time"

	"github.com/syndtr/goleveldb/leveldb"
	"github.com/syndtr/goleveldb/leveldb/opt"
	"github.com/zenon-network/go-zenon/chain/nom"
	"github.com/zenon-network/go-zenon/common/types"
)

type BucketStats struct {
	Name       string  `json:"name"`
	Category   string  `json:"category"`
	Keys       uint64  `json:"keys"`
	KeyBytes   uint64  `json:"key_bytes"`
	ValBytes   uint64  `json:"val_bytes"`
	TotalBytes uint64  `json:"total_bytes"`
	AvgKey     float64 `json:"avg_key_bytes"`
	AvgVal     float64 `json:"avg_val_bytes"`
	PctKeys    float64 `json:"pct_keys"`
	PctBytes   float64 `json:"pct_bytes"`
}

type CensusReport struct {
	DBPath          string                  `json:"db_path"`
	TipHeight       uint64                  `json:"tip_height"`
	TipHash         string                  `json:"tip_hash"`
	GenesisHash     string                  `json:"genesis_hash"`
	TotalKeys       uint64                  `json:"total_keys"`
	TotalKeyBytes   uint64                  `json:"total_key_bytes"`
	TotalValBytes   uint64                  `json:"total_val_bytes"`
	TotalBytes      uint64                  `json:"total_bytes"`
	ScanSeconds     float64                 `json:"scan_seconds"`
	OuterBuckets    map[string]*BucketStats `json:"outer_buckets"`
	FrontierBuckets map[string]*BucketStats `json:"frontier_buckets"`
	AccountSub      map[string]*BucketStats `json:"account_sub_buckets"`
	MailboxSub      map[string]*BucketStats `json:"mailbox_sub_buckets"`
	CategorySummary map[string]*BucketStats `json:"category_summary"`
}

func getVal(ldb *leveldb.DB, key []byte) ([]byte, error) {
	raw, err := ldb.Get(key, nil)
	if err != nil {
		return nil, err
	}
	if len(raw) == 0 {
		return nil, leveldb.ErrNotFound
	}
	return raw[1:], nil
}

func addStat(m map[string]*BucketStats, name, category string, klen, vlen uint64) {
	b, ok := m[name]
	if !ok {
		b = &BucketStats{Name: name, Category: category}
		m[name] = b
	}
	b.Keys++
	b.KeyBytes += klen
	b.ValBytes += vlen
	b.TotalBytes += klen + vlen
}

func finalizeMap(m map[string]*BucketStats, totalKeys, totalBytes uint64) {
	for _, b := range m {
		if b.Keys > 0 {
			b.AvgKey = float64(b.KeyBytes) / float64(b.Keys)
			b.AvgVal = float64(b.ValBytes) / float64(b.Keys)
		}
		if totalKeys > 0 {
			b.PctKeys = 100.0 * float64(b.Keys) / float64(totalKeys)
		}
		if totalBytes > 0 {
			b.PctBytes = 100.0 * float64(b.TotalBytes) / float64(totalBytes)
		}
	}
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

func extractArchive(ldb *leveldb.DB, outPath string, startH, endH uint64) error {
	t0 := time.Now()
	f, err := os.Create(outPath)
	if err != nil {
		return err
	}
	defer f.Close()
	bw := bufio.NewWriterSize(f, 4*1024*1024)

	hdr := make([]byte, 40)
	copy(hdr[0:8], "ZNNA0001")
	binary.LittleEndian.PutUint64(hdr[8:16], startH)
	binary.LittleEndian.PutUint64(hdr[16:24], endH)
	if _, err := bw.Write(hdr); err != nil {
		return err
	}

	var momCount, totalBlocks, nonEmpty, postGenesisBlocks uint64
	var tipHash, startHash types.Hash
	momKey := make([]byte, 10)
	momKey[0] = 0x55
	momKey[1] = 0x02
	blkKey := make([]byte, 31)
	blkKey[0] = 0x55
	blkKey[1] = 0x03
	blkKey[22] = 0x02
	var lenBuf [4]byte

	for h := startH; h <= endH; h++ {
		binary.BigEndian.PutUint64(momKey[2:], h)
		momRaw, err := getVal(ldb, momKey)
		if err != nil {
			return fmt.Errorf("missing momentum at height %d: %w", h, err)
		}
		m, err := nom.DeserializeMomentum(momRaw)
		if err != nil {
			return fmt.Errorf("deserialize momentum %d: %w", h, err)
		}
		if h == startH {
			startHash = m.Hash
		}
		tipHash = m.Hash
		momCount++
		if len(m.Content) > 0 {
			nonEmpty++
		}

		binary.LittleEndian.PutUint32(lenBuf[:], uint32(len(momRaw)))
		if _, err := bw.Write(lenBuf[:]); err != nil {
			return err
		}
		if _, err := bw.Write(momRaw); err != nil {
			return err
		}

		numBlocks := uint32(len(m.Content))
		if h == 1 {
			numBlocks = 0
		}
		binary.LittleEndian.PutUint32(lenBuf[:], numBlocks)
		if _, err := bw.Write(lenBuf[:]); err != nil {
			return err
		}
		if numBlocks > 0 {
			for _, ah := range m.Content {
				copy(blkKey[2:22], ah.Address.Bytes())
				binary.BigEndian.PutUint64(blkKey[23:31], ah.Height)
				blkRaw, err := getVal(ldb, blkKey)
				if err != nil {
					return fmt.Errorf("missing account block h=%d addr=%s ah=%d: %w", h, ah.Address, ah.Height, err)
				}
				binary.LittleEndian.PutUint32(lenBuf[:], uint32(len(blkRaw)))
				if _, err := bw.Write(lenBuf[:]); err != nil {
					return err
				}
				if _, err := bw.Write(blkRaw); err != nil {
					return err
				}
				totalBlocks++
				postGenesisBlocks++
			}
		}
	}

	if err := bw.Flush(); err != nil {
		return err
	}
	binary.LittleEndian.PutUint64(hdr[24:32], momCount)
	binary.LittleEndian.PutUint64(hdr[32:40], totalBlocks)
	if _, err := f.WriteAt(hdr, 0); err != nil {
		return err
	}
	if err := f.Close(); err != nil {
		return err
	}
	sum, sz, err := fileSHA256(outPath)
	if err != nil {
		return err
	}
	fmt.Printf("ARCHIVE %s: heights=%d..=%d moms=%d non_empty=%d post_gen_blocks=%d start_hash=%s tip_hash=%s size=%d sha256=%s time=%v\n",
		outPath, startH, endH, momCount, nonEmpty, postGenesisBlocks, startHash, tipHash, sz, sum, time.Since(t0))
	return nil
}

func extractKVTrace(ldb *leveldb.DB, outPath string, windows [][2]uint64) error {
	t0 := time.Now()
	f, err := os.Create(outPath)
	if err != nil {
		return err
	}
	defer f.Close()
	bw := bufio.NewWriterSize(f, 4*1024*1024)

	hdr := make([]byte, 16)
	copy(hdr[0:8], "ZNKV0001")
	if _, err := bw.Write(hdr); err != nil {
		return err
	}

	var count, totalPatchBytes uint64
	patchKey := make([]byte, 9)
	patchKey[0] = 0x66
	var u64Buf [8]byte
	var u32Buf [4]byte

	for _, w := range windows {
		for h := w[0]; h <= w[1]; h++ {
			binary.BigEndian.PutUint64(patchKey[1:], h)
			raw, err := ldb.Get(patchKey, nil)
			if err != nil {
				return fmt.Errorf("missing patch 0x66 at height %d: %w", h, err)
			}
			binary.LittleEndian.PutUint64(u64Buf[:], h)
			binary.LittleEndian.PutUint32(u32Buf[:], uint32(len(raw)))
			if _, err := bw.Write(u64Buf[:]); err != nil {
				return err
			}
			if _, err := bw.Write(u32Buf[:]); err != nil {
				return err
			}
			if _, err := bw.Write(raw); err != nil {
				return err
			}
			count++
			totalPatchBytes += uint64(len(raw))
		}
	}

	if err := bw.Flush(); err != nil {
		return err
	}
	binary.LittleEndian.PutUint64(hdr[8:16], count)
	if _, err := f.WriteAt(hdr, 0); err != nil {
		return err
	}
	if err := f.Close(); err != nil {
		return err
	}
	sum, sz, err := fileSHA256(outPath)
	if err != nil {
		return err
	}
	fmt.Printf("KV_TRACE %s: records=%d patch_bytes=%d avg_patch=%.1fB size=%d sha256=%s time=%v\n",
		outPath, count, totalPatchBytes, float64(totalPatchBytes)/float64(max(1, count)), sz, sum, time.Since(t0))
	return nil
}

func runCensus(ldb *leveldb.DB, dbPath string, fi *types.HashHeight, genHash types.Hash, outJSON string) error {
	t0 := time.Now()
	rep := CensusReport{
		DBPath:          dbPath,
		TipHeight:       fi.Height,
		TipHash:         fi.Hash.String(),
		GenesisHash:     genHash.String(),
		OuterBuckets:    make(map[string]*BucketStats),
		FrontierBuckets: make(map[string]*BucketStats),
		AccountSub:      make(map[string]*BucketStats),
		MailboxSub:      make(map[string]*BucketStats),
		CategorySummary: make(map[string]*BucketStats),
	}

	it := ldb.NewIterator(nil, &opt.ReadOptions{DontFillCache: true})
	defer it.Release()

	for it.First(); it.Valid(); it.Next() {
		k := it.Key()
		v := it.Value()
		kl := uint64(len(k))
		vl := uint64(len(v))
		rep.TotalKeys++
		rep.TotalKeyBytes += kl
		rep.TotalValBytes += vl
		rep.TotalBytes += kl + vl

		if len(k) == 0 {
			addStat(rep.OuterBuckets, "empty", "unknown", kl, vl)
			continue
		}
		switch k[0] {
		case 0x55:
			addStat(rep.OuterBuckets, "0x55_frontier", "mixed", kl, vl)
			if len(k) < 2 {
				addStat(rep.FrontierBuckets, "0x55_short", "unknown", kl, vl)
				continue
			}
			switch k[1] {
			case 0x00:
				addStat(rep.FrontierBuckets, "0x00_frontier_id", "mutable", kl, vl)
				addStat(rep.CategorySummary, "frontier_mutable", "mutable", kl, vl)
			case 0x01:
				addStat(rep.FrontierBuckets, "0x01_mom_height_by_hash", "write-once-random-hash", kl, vl)
				addStat(rep.CategorySummary, "frontier_write_once_random_hash", "write-once-random-hash", kl, vl)
			case 0x02:
				addStat(rep.FrontierBuckets, "0x02_mom_by_height", "append-only-height", kl, vl)
				addStat(rep.CategorySummary, "frontier_append_only_height", "append-only-height", kl, vl)
			case 0x03:
				addStat(rep.FrontierBuckets, "0x03_account_store", "mixed-account", kl, vl)
				if len(k) >= 23 {
					switch k[22] {
					case 0x00:
						addStat(rep.AccountSub, "0x03_0x00_acct_frontier", "mutable", kl, vl)
						addStat(rep.CategorySummary, "frontier_mutable", "mutable", kl, vl)
					case 0x01:
						addStat(rep.AccountSub, "0x03_0x01_acct_height_by_hash", "write-once-random-hash", kl, vl)
						addStat(rep.CategorySummary, "frontier_write_once_random_hash", "write-once-random-hash", kl, vl)
					case 0x02:
						addStat(rep.AccountSub, "0x03_0x02_acct_block_by_height", "append-only-height", kl, vl)
						addStat(rep.CategorySummary, "frontier_append_only_height", "append-only-height", kl, vl)
					case 0x03:
						addStat(rep.AccountSub, "0x03_0x03_acct_balance", "mutable", kl, vl)
						addStat(rep.CategorySummary, "frontier_mutable", "mutable", kl, vl)
					case 0x04:
						addStat(rep.AccountSub, "0x03_0x04_contract_storage", "mutable", kl, vl)
						addStat(rep.CategorySummary, "frontier_mutable", "mutable", kl, vl)
					case 0x05:
						addStat(rep.AccountSub, "0x03_0x05_chain_plasma", "mutable", kl, vl)
						addStat(rep.CategorySummary, "frontier_mutable", "mutable", kl, vl)
					case 0x06:
						addStat(rep.AccountSub, "0x03_0x06_received_marker", "write-once-random-hash", kl, vl)
						addStat(rep.CategorySummary, "frontier_write_once_random_hash", "write-once-random-hash", kl, vl)
					case 0x07:
						addStat(rep.AccountSub, "0x03_0x07_seq_last_received", "mutable", kl, vl)
						addStat(rep.CategorySummary, "frontier_mutable", "mutable", kl, vl)
					default:
						addStat(rep.AccountSub, fmt.Sprintf("0x03_0x%02x_other", k[22]), "unknown", kl, vl)
						addStat(rep.CategorySummary, "frontier_other", "unknown", kl, vl)
					}
				} else {
					addStat(rep.AccountSub, "0x03_short", "unknown", kl, vl)
					addStat(rep.CategorySummary, "frontier_other", "unknown", kl, vl)
				}
			case 0x04:
				addStat(rep.FrontierBuckets, "0x04_account_mailbox", "mixed-mailbox", kl, vl)
				if len(k) >= 23 {
					switch k[22] {
					case 0x04:
						addStat(rep.MailboxSub, "0x04_0x04_unreceived_perm_index", "write-once-random-hash", kl, vl)
						addStat(rep.CategorySummary, "frontier_write_once_random_hash", "write-once-random-hash", kl, vl)
					case 0x05:
						addStat(rep.MailboxSub, "0x04_0x05_pending_send", "mutable", kl, vl)
						addStat(rep.CategorySummary, "frontier_mutable", "mutable", kl, vl)
					case 0x06:
						addStat(rep.MailboxSub, "0x04_0x06_block_which_receives", "write-once-random-hash", kl, vl)
						addStat(rep.CategorySummary, "frontier_write_once_random_hash", "write-once-random-hash", kl, vl)
					case 0x07:
						addStat(rep.MailboxSub, "0x04_0x07_seq_num_inserted", "mutable", kl, vl)
						addStat(rep.CategorySummary, "frontier_mutable", "mutable", kl, vl)
					case 0x08:
						addStat(rep.MailboxSub, "0x04_0x08_seq_header_by_height", "append-only-height", kl, vl)
						addStat(rep.CategorySummary, "frontier_append_only_height", "append-only-height", kl, vl)
					default:
						addStat(rep.MailboxSub, fmt.Sprintf("0x04_0x%02x_other", k[22]), "unknown", kl, vl)
						addStat(rep.CategorySummary, "frontier_other", "unknown", kl, vl)
					}
				} else {
					addStat(rep.MailboxSub, "0x04_short", "unknown", kl, vl)
					addStat(rep.CategorySummary, "frontier_other", "unknown", kl, vl)
				}
			case 0x05:
				addStat(rep.FrontierBuckets, "0x05_block_confirm_height", "write-once-random-hash", kl, vl)
				addStat(rep.CategorySummary, "frontier_write_once_random_hash", "write-once-random-hash", kl, vl)
			case 0x08:
				addStat(rep.FrontierBuckets, "0x08_acct_znn_balance_mirror", "mutable", kl, vl)
				addStat(rep.CategorySummary, "frontier_mutable", "mutable", kl, vl)
			case 0x09:
				addStat(rep.FrontierBuckets, "0x09_acct_header_by_hash", "write-once-random-hash", kl, vl)
				addStat(rep.CategorySummary, "frontier_write_once_random_hash", "write-once-random-hash", kl, vl)
			default:
				addStat(rep.FrontierBuckets, fmt.Sprintf("0x%02x_other", k[1]), "unknown", kl, vl)
				addStat(rep.CategorySummary, "frontier_other", "unknown", kl, vl)
			}
		case 0x66:
			addStat(rep.OuterBuckets, "0x66_patch_log", "append-only-height", kl, vl)
			addStat(rep.CategorySummary, "outer_patch_0x66", "append-only-height", kl, vl)
		case 0x77:
			addStat(rep.OuterBuckets, "0x77_rollback_log", "append-only-height", kl, vl)
			addStat(rep.CategorySummary, "outer_rollback_0x77", "append-only-height", kl, vl)
		case 0x6d:
			addStat(rep.OuterBuckets, "0x6d_metadata", "metadata", kl, vl)
			addStat(rep.CategorySummary, "outer_metadata_0x6d", "metadata", kl, vl)
		default:
			addStat(rep.OuterBuckets, fmt.Sprintf("0x%02x_other", k[0]), "unknown", kl, vl)
			addStat(rep.CategorySummary, "outer_other", "unknown", kl, vl)
		}
	}
	if err := it.Error(); err != nil {
		return err
	}
	rep.ScanSeconds = time.Since(t0).Seconds()

	finalizeMap(rep.OuterBuckets, rep.TotalKeys, rep.TotalBytes)
	frontierTotalKeys := uint64(0)
	frontierTotalBytes := uint64(0)
	if fb, ok := rep.OuterBuckets["0x55_frontier"]; ok {
		frontierTotalKeys = fb.Keys
		frontierTotalBytes = fb.TotalBytes
	}
	finalizeMap(rep.FrontierBuckets, frontierTotalKeys, frontierTotalBytes)
	finalizeMap(rep.AccountSub, frontierTotalKeys, frontierTotalBytes)
	finalizeMap(rep.MailboxSub, frontierTotalKeys, frontierTotalBytes)
	finalizeMap(rep.CategorySummary, rep.TotalKeys, rep.TotalBytes)

	data, err := json.MarshalIndent(rep, "", "  ")
	if err != nil {
		return err
	}
	if err := os.WriteFile(outJSON, data, 0644); err != nil {
		return err
	}

	fmt.Printf("\n=== FULL MAINNET CENSUS (tip=%d, scan=%.2fs) ===\n", rep.TipHeight, rep.ScanSeconds)
	fmt.Printf("Total keys: %d | KeyBytes: %.2f MiB | ValBytes: %.2f MiB | Uncompressed: %.2f GiB\n",
		rep.TotalKeys, float64(rep.TotalKeyBytes)/(1024*1024), float64(rep.TotalValBytes)/(1024*1024), float64(rep.TotalBytes)/(1024*1024*1024))

	printMap := func(title string, m map[string]*BucketStats) {
		fmt.Printf("\n-- %s --\n", title)
		keys := make([]string, 0, len(m))
		for k := range m {
			keys = append(keys, k)
		}
		sort.Strings(keys)
		for _, k := range keys {
			b := m[k]
			fmt.Printf("  %-34s keys=%10d (%5.2f%%)  avgK=%5.1fB  avgV=%7.1fB  raw=%9.2f MiB (%5.2f%%) [%s]\n",
				b.Name, b.Keys, b.PctKeys, b.AvgKey, b.AvgVal, float64(b.TotalBytes)/(1024*1024), b.PctBytes, b.Category)
		}
	}
	printMap("Outer Prefixes", rep.OuterBuckets)
	printMap("Frontier (0x55) Top-Level", rep.FrontierBuckets)
	printMap("Frontier AccountStore (0x55||0x03) Sub-Prefixes", rep.AccountSub)
	printMap("Frontier Mailbox (0x55||0x04) Sub-Prefixes", rep.MailboxSub)
	printMap("Category Summary (Whole DB)", rep.CategorySummary)
	return nil
}

func main() {
	defaultDB := os.Getenv("MAINNET_NOM_DIR")
	defaultOut := os.Getenv("ZENON_BASELINE_DIR")
	if defaultOut == "" {
		defaultOut = "test/.scratch/v1-baseline"
	}
	dbPath := flag.String("db", defaultDB, "path to read-only mainnet nom LevelDB (or set MAINNET_NOM_DIR)")
	outDir := flag.String("out", defaultOut, "output directory")
	archiveEnd := flag.Uint64("archive-end", 30000, "end height for contiguous Alphanet archive")
	skipCensus := flag.Bool("skip-census", false, "skip full DB key census")
	flag.Parse()

	if *dbPath == "" {
		fmt.Fprintf(os.Stderr, "error: set -db or MAINNET_NOM_DIR to a read-only mainnet nom LevelDB directory\n")
		os.Exit(2)
	}
	if err := os.MkdirAll(*outDir, 0755); err != nil {
		fmt.Fprintf(os.Stderr, "mkdir failed: %v\n", err)
		os.Exit(1)
	}

	ldb, err := leveldb.OpenFile(*dbPath, &opt.Options{ReadOnly: true})
	if err != nil {
		fmt.Fprintf(os.Stderr, "open failed: %v\n", err)
		os.Exit(1)
	}
	defer ldb.Close()

	fiBytes, err := getVal(ldb, []byte{0x55, 0x00})
	if err != nil {
		fmt.Fprintf(os.Stderr, "read frontier failed: %v\n", err)
		os.Exit(1)
	}
	fi, err := types.DeserializeHashHeight(fiBytes)
	if err != nil {
		fmt.Fprintf(os.Stderr, "deserialize frontier failed: %v\n", err)
		os.Exit(1)
	}
	m1Key := make([]byte, 10)
	m1Key[0] = 0x55
	m1Key[1] = 0x02
	binary.BigEndian.PutUint64(m1Key[2:], 1)
	m1Raw, err := getVal(ldb, m1Key)
	if err != nil {
		fmt.Fprintf(os.Stderr, "read genesis failed: %v\n", err)
		os.Exit(1)
	}
	m1, err := nom.DeserializeMomentum(m1Raw)
	if err != nil {
		fmt.Fprintf(os.Stderr, "deserialize genesis failed: %v\n", err)
		os.Exit(1)
	}

	if err := extractArchive(ldb, filepath.Join(*outDir, "alphanet_archive.bin"), 1, *archiveEnd); err != nil {
		fmt.Fprintf(os.Stderr, "extractArchive failed: %v\n", err)
		os.Exit(1)
	}

	kvWindows := [][2]uint64{
		{100001, 110000},
		{fi.Height - 9999, fi.Height},
	}
	if err := extractKVTrace(ldb, filepath.Join(*outDir, "kv_trace_alphanet.bin"), kvWindows); err != nil {
		fmt.Fprintf(os.Stderr, "extractKVTrace failed: %v\n", err)
		os.Exit(1)
	}

	if !*skipCensus {
		if err := runCensus(ldb, *dbPath, fi, m1.Hash, filepath.Join(*outDir, "kv_stats_mainnet.json")); err != nil {
			fmt.Fprintf(os.Stderr, "runCensus failed: %v\n", err)
			os.Exit(1)
		}
	}
}
