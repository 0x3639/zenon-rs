import Base
import ./selector_rpc.bend as M

# Deterministic trace printer for the selector_rpc formal model, consumed by the
# Phase 7 layer-local Rust differential parity tests (bend_selector_rpc.rs)
# against zenon-pillar::MomentumContentSelector and the zenon-node JSON-RPC
# batch handler. Self-contained (depends only on Base and ./selector_rpc.bend).
#
# Trace.one(q) format per Query variant (lists are comma-joined, "-" if empty):
#   QContent{cfg, blocks}
#     -> "content <hashes> wire <n> proto <n> plasma <n> contracts <n>"
#        Content(blocks) = filterBlocksToCommit(sortBlocksByPriority(blocks)):
#        committed hashes in momentum order, then the final sizeEstimate
#        (start + Σ wire+entry), protoSizeEstimate, basePlasma and
#        contractBlockCount.
#   QFilter{cfg, blocks}
#     -> "filter <hashes> wire <n> proto <n> plasma <n> contracts <n>"
#        filterBlocksToCommit alone, on blocks already in priority order.
#   QSort{blocks}
#     -> "sort <hashes>"   (sortBlocksByPriority)
#   QCmp{a, b}
#     -> "cmp sel <gt|eq|lt> pool <true|false>"
#        compareBlockPriority(a, b) and AccountPool replacement (a replaces b).
#   QRpc{max_bytes, items}
#     -> "rpc reject_too_large" | "rpc reject_empty"
#      | "rpc answers <answers> exec <n>"
#        with the batch item cap Rpc.max_batch_items() (1000) and the given
#        response budget; each answer is "ok:<id>", "err:<id>:<code>" or
#        "err:null:<code>", code -32003 (budget) or -32600 (invalid request);
#        exec counts executed calls and notifications.

type Query is Data:
  QContent{cfg: M.Cfg, blocks: +List<M.Blk>}
  QFilter{cfg: M.Cfg, blocks: +List<M.Blk>}
  QSort{blocks: +List<M.Blk>}
  QCmp{a: M.Blk, b: M.Blk}
  QRpc{max_bytes: Nat, items: +List<M.RpcItem>}

def Trace.hashes.go(+xs: +List<M.Blk>) -> String:
  match xs:
    case Nil{}:
      ""
    case Con{b, t}:
      "," ++ Nat.show(M.Blk.hash(b)) ++ Trace.hashes.go(t)

def Trace.hashes(+xs: +List<M.Blk>) -> String:
  match xs:
    case Nil{}:
      "-"
    case Con{b, t}:
      Nat.show(M.Blk.hash(b)) ++ Trace.hashes.go(t)

def Trace.selected(+tag: String, +start: Nat, +xs: +List<M.Blk>) -> String:
  tag ++ " " ++ Trace.hashes(xs)
    ++ " wire " ++ Nat.show(M.Wire.fold(xs, start))
    ++ " proto " ++ Nat.show(M.Proto.fold(xs, 0n))
    ++ " plasma " ++ Nat.show(M.Plasma.fold(xs, 0n))
    ++ " contracts " ++ Nat.show(M.CCount.fold(xs, 0n))

def Trace.cfg_start(+cfg: M.Cfg) -> Nat:
  match cfg:
    case M.Cfg{start, _, _, _, _}:
      start

def Trace.cmp(+c: Cmp) -> String:
  match c:
    case GT{}:
      "gt"
    case EQ{}:
      "eq"
    case LT{}:
      "lt"

def Trace.bool(+b: Bool) -> String:
  match b:
    case True{}:
      "true"
    case False{}:
      "false"

def Trace.code(+c: M.RpcCode) -> String:
  match c:
    case M.CodeResponseTooLarge{}:
      "-32003"
    case M.CodeInvalidRequest{}:
      "-32600"

def Trace.ans(+a: M.RpcAns) -> String:
  match a:
    case M.AOk{id}:
      "ok:" ++ Nat.show(id)
    case M.AErr{id, c}:
      "err:" ++ Nat.show(id) ++ ":" ++ Trace.code(c)
    case M.ANull{c}:
      "err:null:" ++ Trace.code(c)

def Trace.answers.go(+xs: +List<M.RpcAns>) -> String:
  match xs:
    case Nil{}:
      ""
    case Con{a, t}:
      "," ++ Trace.ans(a) ++ Trace.answers.go(t)

def Trace.answers(+xs: +List<M.RpcAns>) -> String:
  match xs:
    case Nil{}:
      "-"
    case Con{a, t}:
      Trace.ans(a) ++ Trace.answers.go(t)

def Trace.rpc(+o: M.RpcOut) -> String:
  match o:
    case M.RpcRejectTooLarge{}:
      "rpc reject_too_large"
    case M.RpcRejectEmpty{}:
      "rpc reject_empty"
    case M.RpcReply{M.ExecOut{ans, n}}:
      "rpc answers " ++ Trace.answers(ans) ++ " exec " ++ Nat.show(n)

def Trace.one(+q: Query) -> String:
  match q:
    case QContent{cfg, blocks}:
      Trace.selected("content", Trace.cfg_start(cfg), M.Sel.content(cfg, blocks))
    case QFilter{cfg, blocks}:
      Trace.selected("filter", Trace.cfg_start(cfg), M.Sel.filter(cfg, blocks))
    case QSort{blocks}:
      "sort " ++ Trace.hashes(M.Sort.content(blocks))
    case QCmp{a, b}:
      "cmp sel " ++ Trace.cmp(M.Sel.compare(a, b)) ++ " pool " ++ Trace.bool(M.Pool.replaces(a, b))
    case QRpc{mb, items}:
      Trace.rpc(M.Rpc.serve(M.RpcCfg{M.Rpc.max_batch_items(), mb}, items))

def Trace.run.go(+xs: +List<Query>) -> String:
  match xs:
    case Nil{}:
      ""
    case Con{h, t}:
      " | " ++ Trace.one(h) ++ Trace.run.go(t)

def Trace.run(+xs: +List<Query>) -> String:
  match xs:
    case Nil{}:
      ""
    case Con{h, t}:
      Trace.one(h) ++ Trace.run.go(t)
