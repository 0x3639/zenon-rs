// Command statedump writes the state of a go-zenon-v1 node that does not run.
//
//	statedump <data directory>
//
// The first line is "<height> <hash>" of the last momentum. Every entry of the state after that
// momentum follows as "<hex key> <hex value>", in key order. The database is opened read-only.
//
// It uses internal packages, so build.sh compiles it inside an export of go-zenon-v1.
package main

import (
	"bufio"
	"fmt"
	"os"
	"path/filepath"

	"github.com/zenon-network/go-zenon-v1/internal/chain"
	"github.com/zenon-network/go-zenon-v1/internal/storage"
	"github.com/zenon-network/go-zenon-v1/internal/storage/pebble"
)

func main() {
	if len(os.Args) != 2 {
		fmt.Fprintln(os.Stderr, "usage: statedump <data directory>")
		os.Exit(2)
	}
	if err := dump(filepath.Join(os.Args[1], "nom")); err != nil {
		fmt.Fprintln(os.Stderr, "statedump:", err)
		os.Exit(1)
	}
}

func dump(dir string) error {
	db, err := pebble.Open(dir, pebble.Config{ReadOnly: true, ErrorIfNotExists: true})
	if err != nil {
		return err
	}
	defer db.Close()
	store, err := storage.NewVersionedStore(db.AsKVEngine(), storage.DefaultVersionedOptions())
	if err != nil {
		return err
	}
	defer store.Close()
	view := store.AcquireView()
	if view == nil {
		return storage.ErrClosed
	}
	defer view.Release()

	w := bufio.NewWriterSize(os.Stdout, 1<<20)
	fmt.Fprintf(w, "%d %x\n", view.Height, view.Hash[:])
	it, err := chain.NewMomentumStoreReader(view, nil, nil, nil).KVReader().NewIter(nil, nil)
	if err != nil {
		return err
	}
	defer it.Close()
	for ok := it.First(); ok; ok = it.Next() {
		fmt.Fprintf(w, "%x %x\n", it.Key(), it.Value())
	}
	if err := it.Error(); err != nil {
		return err
	}
	return w.Flush()
}
