//! When two answers count as different.
//!
//! An answer depends on the chain, so nodes are compared only while they all have the same
//! frontier, from before the question until after the answers. Then:
//!
//! - What depends on nothing but the confirmed chain has to be the same at once. One difference is a
//!   finding, also if the nodes agree when they are asked again.
//! - What also reads the account pool has to be the same at once if all nodes have the same account
//!   blocks waiting. Gossip takes a moment to bring a block to all of them. Only if their pools
//!   differ or change is the question put again, at the next frontier.
//! - `stats.syncInfo` names the heads of the peers, which a node learns with the next message of
//!   each. It is put again too.
//!
//! What is put again may differ at [`TRIPS`] frontiers. Every question that needs it is counted by
//! its name, so that a difference that comes and goes shows in the output.
//!
//! A batch whose answers differ is a finding of its own if none of its questions, put alone, is one.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{json, Value};

use crate::shim::Result;

/// Frontiers at which a question may be answered differently if it is put again.
pub const TRIPS: usize = 5;
/// How often a momentum may come between a question and its answers before the comparison gives up.
const MOVED: usize = 200;

/// One question: a method and its parameters (`None` leaves `params` out of the request).
#[derive(Debug, Clone, PartialEq)]
pub struct Query {
    pub method: String,
    pub params: Option<Value>,
}

pub fn ask(method: &str, params: Value) -> Query {
    Query {
        method: method.to_owned(),
        params: Some(params),
    }
}

impl Query {
    pub fn request(&self, id: usize) -> Value {
        let mut req = json!({ "jsonrpc": "2.0", "id": id, "method": self.method });
        if let Some(params) = &self.params {
            req["params"] = params.clone();
        }
        req
    }

    /// What its answer depends on, from the code of go-zenon-v1 (`internal/rpc/api_*.go`).
    fn depends_on(&self) -> Depends {
        match self.method.as_str() {
            "stats.syncInfo" => Depends::Moment,
            // `getAccountBlockByHash` finds only confirmed blocks. `publishRawTransaction`,
            // `subscribe` and `unsubscribe` are only ever asked with parameters that they refuse.
            "ledger.getUnconfirmedBlocksByAddress"
            | "ledger.getFrontierAccountBlock"
            | "ledger.getAccountBlocksByHeight"
            | "ledger.getAccountBlocksByPage"
            | "ledger.getAccountInfoByAddress"
            | "ledger.getUnreceivedBlocksByAddress" => Depends::Pool,
            // `contractVmContext` reads a contract with the blocks of it that wait, and
            // `queryUsedChainPlasmaDelta` those of the account.
            m if m.starts_with("embedded.") => Depends::Pool,
            _ => Depends::Chain,
        }
    }
}

/// What an answer depends on besides the frontier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Depends {
    Chain,
    Pool,
    Moment,
}

/// The body of a request with these questions: a batch, if there is more than one.
pub fn body_of(queries: &[Query]) -> String {
    match queries {
        [one] => one.request(1).to_string(),
        many => Value::Array(
            many.iter()
                .enumerate()
                .map(|(i, x)| x.request(i + 1))
                .collect(),
        )
        .to_string(),
    }
}

/// What the nodes answered to one body.
#[derive(Debug, Clone)]
pub struct Round {
    /// One answer of each node.
    pub answers: Vec<String>,
    /// The frontier of all nodes. `None`: it moved.
    pub height: Option<u64>,
    /// All nodes had the same account blocks waiting, before and after.
    pub same_pools: bool,
}

/// How the answer of a node that gave none begins.
pub const NO_ANSWER: &str = "no answer";

impl Round {
    /// Whether the nodes gave the same answer. go-zenon-v1 gives none of the questions of the suite
    /// another status than 200, also if it refuses them (`HTTPServer.serveHTTP`).
    fn agrees(&self) -> bool {
        self.answers
            .iter()
            .all(|a| *a == self.answers[0] && a.starts_with("200 "))
    }
}

/// The nodes that are compared.
pub trait Nodes {
    /// Puts `body` to every node. `pools`: whether [`Round::same_pools`] is needed.
    async fn ask(&mut self, body: &str, pools: bool) -> Result<Round>;
    /// Waits for the next frontier. False: there will be none.
    async fn next_frontier(&mut self) -> Result<bool>;
}

/// Questions that the nodes answer differently, with the answer of each node. More than one: only
/// together.
#[derive(Debug)]
pub struct Difference {
    pub queries: Vec<Query>,
    pub answers: Vec<String>,
}

/// What a comparison has shown.
#[derive(Debug, Default)]
pub struct Compared {
    pub found: Vec<Difference>,
    /// The methods of the questions that were answered differently and put again, and how often.
    pub again: BTreeMap<String, usize>,
    /// How often a momentum came between a question and its answers.
    pub moved: usize,
}

/// Questions that have no verdict yet.
struct Open {
    queries: Vec<Query>,
    /// Frontiers at which they were answered differently.
    at: BTreeSet<u64>,
    /// The batch that they were in when the nodes answered it differently.
    batch: Option<usize>,
}

/// A batch that the nodes answered differently.
struct Batch {
    difference: Difference,
    /// Its questions that have no verdict yet.
    open: usize,
    /// Whether one of them is the reason.
    explained: bool,
}

/// Which of `queries` the nodes answered differently, as far as the answers show it.
fn which<'a>(queries: &'a [Query], answers: &[String]) -> Vec<&'a Query> {
    let lists: Vec<Vec<Value>> = answers
        .iter()
        .map(|a| {
            let body = a.split_once(' ').map_or("", |(_, body)| body);
            serde_json::from_str(body).unwrap_or_default()
        })
        .collect();
    queries
        .iter()
        .enumerate()
        .filter(|(i, _)| {
            let at = |l: &Vec<Value>| l.get(*i).cloned();
            queries.len() == 1 || lists.iter().any(|l| at(l) != at(&lists[0]))
        })
        .map(|(_, q)| q)
        .collect()
}

/// Puts every question to every node, `batch` in one request.
pub async fn compare(
    nodes: &mut impl Nodes,
    mut queries: Vec<Query>,
    batch: usize,
) -> Result<Compared> {
    let mut result = Compared::default();
    let mut batches: Vec<Batch> = Vec::new();
    // Questions of one request have to depend on the same things.
    queries.sort_by_key(Query::depends_on);
    let mut open: Vec<Open> = queries
        .chunk_by(|a, b| a.depends_on() == b.depends_on())
        .flat_map(|same| same.chunks(batch))
        .map(|c| Open {
            queries: c.to_vec(),
            at: BTreeSet::new(),
            batch: None,
        })
        .collect();
    // The next question is taken from the end.
    open.reverse();
    let mut later: Vec<Open> = Vec::new();
    // False: there is no next frontier, so everything has to be decided at this one.
    let mut goes_on = true;
    loop {
        let Some(mut o) = open.pop() else {
            if later.is_empty() {
                break;
            }
            goes_on = nodes.next_frontier().await?;
            open.append(&mut later);
            open.reverse();
            continue;
        };
        let depends = o.queries[0].depends_on();
        let round = nodes
            .ask(&body_of(&o.queries), depends == Depends::Pool)
            .await?;
        let different = !round.agrees();
        if different {
            let Some(height) = round.height else {
                result.moved += 1;
                if result.moved > MOVED {
                    bail!("the comparison does not come to an end: {:?}", o.queries[0]);
                }
                open.push(o);
                continue;
            };
            o.at.insert(height);
            let decided = match depends {
                Depends::Chain => true,
                Depends::Pool => round.same_pools,
                Depends::Moment => false,
            };
            if !decided && goes_on && o.at.len() < TRIPS {
                for q in which(&o.queries, &round.answers) {
                    *result.again.entry(q.method.clone()).or_default() += 1;
                }
                later.push(o);
                continue;
            }
            if o.queries.len() > 1 {
                // Each alone, at once, to see which it is.
                open.extend(o.queries.iter().rev().map(|q| Open {
                    queries: vec![q.clone()],
                    at: BTreeSet::new(),
                    batch: Some(batches.len()),
                }));
                batches.push(Batch {
                    open: o.queries.len(),
                    explained: false,
                    difference: Difference {
                        queries: o.queries,
                        answers: round.answers,
                    },
                });
                continue;
            }
        }
        if let Some(b) = o.batch {
            batches[b].open -= 1;
            batches[b].explained |= different;
        }
        if different {
            result.found.push(Difference {
                queries: o.queries,
                answers: round.answers,
            });
        }
    }
    for b in batches {
        assert_eq!(b.open, 0, "every question of a batch has a verdict");
        if !b.explained {
            result.found.push(b.difference);
        }
    }
    Ok(result)
}

/// Puts one body to every node. Again only if a momentum came in between. Returns the answers if
/// they differ.
pub async fn compare_body(nodes: &mut impl Nodes, body: &str) -> Result<Option<Vec<String>>> {
    for _ in 0..MOVED {
        let round = nodes.ask(body, false).await?;
        if round.agrees() {
            return Ok(None);
        }
        if round.height.is_some() {
            return Ok(Some(round.answers));
        }
    }
    bail!("a momentum came each of {MOVED} times")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Two nodes with made answers.
    struct Made<F> {
        /// The answers of both to a body, and whether their pools are the same, by the frontier and
        /// the number of the question.
        answer: F,
        height: u64,
        asked: usize,
        /// Frontiers after which the chain stands still.
        last: u64,
        /// Questions during which the frontier moves.
        moves: Vec<usize>,
    }

    impl<F: Fn(&Value, u64, usize) -> [String; 2]> Nodes for Made<F> {
        async fn ask(&mut self, body: &str, _: bool) -> Result<Round> {
            self.asked += 1;
            let answers = (self.answer)(&serde_json::from_str(body)?, self.height, self.asked);
            Ok(Round {
                answers: answers.to_vec(),
                height: (!self.moves.contains(&self.asked)).then_some(self.height),
                same_pools: self.height >= 3,
            })
        }

        async fn next_frontier(&mut self) -> Result<bool> {
            if self.height == self.last {
                return Ok(false);
            }
            self.height += 1;
            Ok(true)
        }
    }

    fn made<F: Fn(&Value, u64, usize) -> [String; 2]>(answer: F) -> Made<F> {
        Made {
            answer,
            height: 1,
            asked: 0,
            last: 100,
            moves: Vec::new(),
        }
    }

    /// Compares and returns the methods of each finding, and those that were put again.
    fn run(
        mut nodes: Made<impl Fn(&Value, u64, usize) -> [String; 2]>,
        methods: &[&str],
        batch: usize,
    ) -> (Vec<Vec<String>>, BTreeMap<String, usize>) {
        let queries = methods.iter().map(|m| ask(m, json!([]))).collect();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("a runtime");
        let c = runtime
            .block_on(compare(&mut nodes, queries, batch))
            .expect("a comparison");
        let methods = |d: &Difference| d.queries.iter().map(|q| q.method.clone()).collect();
        (c.found.iter().map(methods).collect(), c.again)
    }

    /// The answers of a node to a body: each call by its method. `odd` says what is added to it.
    fn text(body: &Value, odd: impl Fn(&str) -> bool) -> String {
        let one = |call: &Value| {
            let method = call["method"].as_str().expect("a method");
            format!("\"{method}{}\"", if odd(method) { "!" } else { "" })
        };
        match body.as_array() {
            Some(calls) => {
                let all: Vec<_> = calls.iter().map(one).collect();
                format!("200 [{}]", all.join(","))
            }
            None => format!("200 {}", one(body)),
        }
    }

    const NONE: BTreeMap<String, usize> = BTreeMap::new();
    const CHAIN: &str = "ledger.getMomentumByHash";
    const POOL: &str = "ledger.getFrontierAccountBlock";
    const SYNC: &str = "stats.syncInfo";

    fn same(body: &Value) -> [String; 2] {
        [text(body, |_| false), text(body, |_| false)]
    }

    #[test]
    fn nodes_that_agree_have_no_difference() {
        let (found, again) = run(made(|b, _, _| same(b)), &[CHAIN, POOL, SYNC, CHAIN], 2);
        assert_eq!((found.len(), again), (0, NONE));
    }

    #[test]
    fn a_batch_that_differs_is_a_finding_though_each_question_alone_is_not() {
        // The second node answers a batch in the wrong order, or not at all.
        for wrong in ["200 [2,1]", "400 too many", "200 []"] {
            let nodes = made(|b: &Value, _, _| match b.is_array() {
                true => [text(b, |_| false), wrong.to_owned()],
                false => same(b),
            });
            let (found, again) = run(nodes, &[CHAIN, "rpc.modules", CHAIN], 48);
            assert_eq!(found, [[CHAIN, "rpc.modules", CHAIN]]);
            assert_eq!(again, NONE);
        }
        // Also if the questions read the pool, and the pools are the same.
        let mut nodes = made(|b: &Value, _, _| match b.is_array() {
            true => [text(b, |_| false), "200 []".to_owned()],
            false => same(b),
        });
        nodes.height = 3;
        assert_eq!(run(nodes, &[POOL, POOL], 48).0, [[POOL, POOL]]);
    }

    #[test]
    fn the_question_of_a_batch_that_differs_is_named() {
        let nodes = made(|b: &Value, _, _| [text(b, |_| false), text(b, |m| m == CHAIN)]);
        let (found, again) = run(nodes, &["rpc.modules", CHAIN, "ledger.string"], 48);
        assert_eq!((found, again), (vec![vec![CHAIN.to_owned()]], NONE));
    }

    #[test]
    fn a_difference_of_the_chain_that_goes_away_is_a_finding() {
        // Only the first time, alone and in a batch.
        let nodes = || made(|b: &Value, _, n| [text(b, |_| false), text(b, |_| n == 1)]);
        assert_eq!(run(nodes(), &[CHAIN], 1).0, [[CHAIN]]);
        assert_eq!(run(nodes(), &[CHAIN, CHAIN], 48).0, [[CHAIN, CHAIN]]);
    }

    #[test]
    fn a_difference_of_equal_pools_is_a_finding_at_once() {
        // The pools of the made nodes are the same from the third frontier on.
        let mut nodes = made(|b: &Value, _, n| [text(b, |_| false), text(b, |_| n == 1)]);
        nodes.height = 3;
        assert_eq!(run(nodes, &[POOL], 1), (vec![vec![POOL.to_owned()]], NONE));
    }

    #[test]
    fn a_difference_of_unequal_pools_is_put_again_and_counted() {
        let until = |h: u64| {
            made(move |b: &Value, at, _| [text(b, |_| false), text(b, |m| m == POOL && at < h)])
        };
        let other = "embedded.token.getAll";
        let (found, again) = run(until(3), &[POOL, other], 48);
        assert_eq!(found.len(), 0);
        assert_eq!(again, BTreeMap::from([(POOL.to_owned(), 2)]));
        // Still there when the pools are the same.
        assert_eq!(run(until(4), &[POOL, other], 48).0, [[POOL]]);
    }

    #[test]
    fn a_difference_of_the_moment_may_last_for_four_frontiers() {
        let until =
            |h: u64| made(move |b: &Value, at, _| [text(b, |_| false), text(b, |_| at < h)]);
        let (found, again) = run(until(5), &[SYNC], 1);
        assert_eq!(found.len(), 0);
        assert_eq!(again, BTreeMap::from([(SYNC.to_owned(), 4)]));
        assert_eq!(run(until(6), &[SYNC], 1).0, [[SYNC]]);
        // No next frontier will come.
        let mut nodes = until(5);
        nodes.last = 2;
        assert_eq!(run(nodes, &[SYNC], 1).0, [[SYNC]]);
    }

    #[test]
    fn a_momentum_between_question_and_answers_decides_nothing() {
        let mut nodes = made(|b: &Value, _, n| [text(b, |_| false), text(b, |_| n < 3)]);
        nodes.moves = vec![1, 2];
        assert_eq!(run(nodes, &[CHAIN], 1), (vec![], NONE));
        let mut nodes = made(|b: &Value, _, n| [text(b, |_| false), text(b, |_| n < 4)]);
        nodes.moves = vec![1, 2];
        assert_eq!(run(nodes, &[CHAIN], 1).0, [[CHAIN]]);
    }

    #[test]
    fn nodes_that_do_not_answer_do_not_agree() {
        for text in [NO_ANSWER, "503 {}", "404 page not found", "", "2000 {}"] {
            let nodes = made(|_: &Value, _, _| [text.into(), text.into()]);
            assert_eq!(run(nodes, &[CHAIN], 1).0, [[CHAIN]], "{text}");
        }
    }

    #[test]
    fn a_body_is_put_again_only_after_a_momentum() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("a runtime");
        let mut nodes = made(|b: &Value, _, n| [text(b, |_| false), text(b, |_| n < 3)]);
        let body = body_of(&[ask(CHAIN, json!([]))]);
        let found = runtime.block_on(compare_body(&mut nodes, &body));
        assert!(found.expect("a comparison").is_some());
        let mut nodes = made(|b: &Value, _, n| [text(b, |_| false), text(b, |_| n < 3)]);
        nodes.moves = vec![1, 2];
        let found = runtime.block_on(compare_body(&mut nodes, &body));
        assert!(found.expect("a comparison").is_none());
        assert_eq!(nodes.asked, 3);
    }
}
