import Base
import ../ledger/trace.bend as T
import ./plasma.bend as P

# Prints what the plasma model does with a sequence of actions, in the form
# the Go/Rust comparison harness prints for the node: one letter per non-Tick
# action (A accepted, R refused), then QSR balances, fused capacities, locked
# pending fused plasma (used), fusion count, pending count, height, spork
# enforced flag (1/0), fusion_price, and work_price.

def Trace.mark(a: P.Action, o: P.Out) -> String:
  match a o:
    case P.Tick{} o:
      ""
    case a P.Refused{}:
      "R"
    case a P.Accepted{state}:
      "A"

def Trace.steps(+as: +List<P.Action>, +s: P.State) -> String:
  match as:
    case Nil{}:
      ""
    case Con{a, t}:
      Trace.mark(a, P.step(s, a)) ++ Trace.steps(t, P.apply(s, a))

def Trace.bit(+b: Bool) -> String:
  match b:
    case False{}:
      "0"
    case True{}:
      "1"

def Trace.pending_count(+ps: +List<P.PendingBlock>) -> Nat:
  match ps:
    case Nil{}:
      0n
    case Con{b, t}:
      1n+Trace.pending_count(t)

def Trace.pad(+ks: +List<Nat>, +vs: +List<Nat>) -> +List<Nat>:
  match ks vs:
    case Nil{} _:
      Nil{}
    case Con{_, kt} Nil{}:
      Con{0n, Trace.pad(kt, Nil{})}
    case Con{_, kt} Con{v, vt}:
      Con{v, Trace.pad(kt, vt)}

def Trace.end(+s: P.State) -> String:
  match s:
    case P.State{bals, fused, used, fusions, pending, height, next, spork, P.Prices{fp, wp, sc}, mf, mp, params}:
      T.Trace.nats(bals) ++ " fused" ++ T.Trace.nats(Trace.pad(bals, fused)) ++ " used" ++ T.Trace.nats(Trace.pad(bals, used)) ++ " fusions " ++ Nat.show(P.Fusions.count(fusions)) ++ " pending " ++ Nat.show(Trace.pending_count(pending)) ++ " h " ++ Nat.show(height) ++ " spork " ++ Trace.bit(P.Spork.enforced(spork, height)) ++ " prices " ++ Nat.show(fp) ++ " " ++ Nat.show(wp)

def Trace.run(+as: +List<P.Action>, +s: P.State) -> String:
  Trace.steps(as, s) ++ Trace.end(P.run(as, s))
