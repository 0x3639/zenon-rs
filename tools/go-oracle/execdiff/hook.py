#!/usr/bin/env python3
"""hook.py <go-zenon-v1 export> <output dir>: writes the build overlay of execdiff-hook.

It adds an observer variable to package supervisor and calls it where a contract receive is rolled
back. The exported tree itself stays unchanged.
"""
import json
import os
import sys

ANCHOR = """	methodErr error,
) (*chain.AccountBlockTransaction, error) {
	ctx.Reset()
"""
CALL = """	if OnEmbeddedRollback != nil {
		OnEmbeddedRollback(sendBlock, methodErr)
	}
"""
DECLARATION = """package supervisor

import "github.com/zenon-network/go-zenon-v1/internal/nom"

// OnEmbeddedRollback observes rolled back contract receives; it never changes the execution.
var OnEmbeddedRollback func(send *nom.AccountBlock, cause error)
"""

tree, out = (os.path.abspath(p) for p in sys.argv[1:3])
package = os.path.join(tree, "internal/vm/supervisor")
with open(os.path.join(package, "vm.go")) as f:
    source = f.read()
if source.count(ANCHOR) != 1:
    sys.exit("error: hook.py no longer finds the rollback function in internal/vm/supervisor/vm.go")
files = {
    "vm.go": source.replace(ANCHOR, ANCHOR.replace("	ctx.Reset()\n", CALL + "	ctx.Reset()\n")),
    "execdiff_hook.go": DECLARATION,
}
for name, text in files.items():
    with open(os.path.join(out, name), "w") as f:
        f.write(text)
with open(os.path.join(out, "overlay.json"), "w") as f:
    replace = {os.path.join(package, n): os.path.join(out, n) for n in files}
    json.dump({"Replace": replace}, f, indent=1)
