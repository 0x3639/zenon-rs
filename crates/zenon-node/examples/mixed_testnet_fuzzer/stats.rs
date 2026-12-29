//! The three `stats` answers that describe the process and not the chain. Their fields, types and
//! order have to be those of go-zenon-v1 (`internal/rpc/api_stats.go`), and the values the same
//! wherever they do not belong to one process.

use std::collections::{BTreeMap, BTreeSet};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::answers::ask;
use crate::cluster::{MixedCluster, NodeImpl};
use crate::compare::first_difference;
use crate::shim::Result;

/// An answer whose result is a `T`.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Reply<T> {
    jsonrpc: String,
    id: u64,
    result: T,
}

/// `OSInfoResponse`.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct OsInfo {
    os: String,
    platform: String,
    platform_family: String,
    platform_version: String,
    kernel_version: String,
    memory_total: u64,
    memory_free: u64,
    #[serde(rename = "numCPU")]
    num_cpu: u32,
    num_goroutine: u32,
}

/// `ProcessInfo`.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProcessInfo {
    version: String,
    commit: String,
}

/// `NetworkInfoResponse`.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct NetworkInfo {
    num_peers: usize,
    peers: Vec<PeerInfo>,
    #[serde(rename = "self")]
    own: PeerInfo,
}

/// `PeerNetworkInfo`.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PeerInfo {
    public_key: String,
    ip: String,
    name: String,
}

const METHODS: [&str; 3] = ["stats.osInfo", "stats.processInfo", "stats.networkInfo"];

/// What one node answers to [`METHODS`], with the HTTP status.
struct Answers {
    name: String,
    /// What `znnd version` prints.
    program: String,
    texts: [(u16, String); 3],
}

/// The result in an answer, which has exactly the bytes that go-zenon-v1 writes for these values.
fn result_of<T: Serialize + DeserializeOwned>(
    (status, text): &(u16, String),
) -> std::result::Result<T, String> {
    if *status != 200 {
        return Err(format!("the HTTP status is {status}: {text}"));
    }
    let reply: Reply<T> = serde_json::from_str(text).map_err(|e| format!("{e}: {text}"))?;
    // Every body ends with a new line.
    let want = serde_json::to_string(&reply).map_err(|e| e.to_string())? + "\n";
    if *text != want {
        return Err(first_difference(&want, text));
    }
    if reply.id != 1 || reply.jsonrpc != "2.0" {
        return Err(format!("not the answer to this question: {text}"));
    }
    Ok(reply.result)
}

/// Everything that is wrong in the answers of these nodes, of which each knows all others.
fn wrong_stats(nodes: &[Answers]) -> Vec<String> {
    let mut wrong = Vec::new();
    let mut os: Vec<(&str, OsInfo)> = Vec::new();
    let mut known: Vec<(&str, BTreeSet<PeerInfo>)> = Vec::new();
    for n in nodes {
        let mut say = |method: usize, what: String| {
            wrong.push(format!("{} of {}: {what}", METHODS[method], n.name));
        };
        match result_of::<OsInfo>(&n.texts[0]) {
            Err(e) => say(0, e),
            Ok(o) => {
                let texts = [
                    &o.os,
                    &o.platform,
                    &o.platform_family,
                    &o.platform_version,
                    &o.kernel_version,
                ];
                let numbers = [
                    o.memory_total,
                    o.memory_free,
                    o.num_cpu.into(),
                    o.num_goroutine.into(),
                ];
                let empty = texts.iter().any(|t| t.is_empty()) || numbers.contains(&0);
                if empty || o.memory_free > o.memory_total {
                    say(0, format!("{o:?}"));
                }
                os.push((&n.name, o));
            }
        }
        match result_of::<ProcessInfo>(&n.texts[1]) {
            Err(e) => say(1, e),
            Ok(p) => {
                let program = format!("znnd version {} (commit {})", p.version, p.commit);
                if program != n.program || p.version.is_empty() || p.commit.is_empty() {
                    say(1, format!("{p:?}, but it is {:?}", n.program));
                }
            }
        }
        match result_of::<NetworkInfo>(&n.texts[2]) {
            Err(e) => say(2, e),
            Ok(w) => {
                if w.num_peers != w.peers.len() {
                    say(2, format!("{} peers, not {}", w.peers.len(), w.num_peers));
                }
                if w.own.name != "*self*" {
                    say(2, format!("it calls its own node {:?}", w.own.name));
                }
                let mut keys = BTreeSet::from([&w.own.public_key]);
                for p in w.peers.iter().filter(|p| !keys.insert(&p.public_key)) {
                    say(2, format!("{p:?} is there twice"));
                }
                // The peers come in the order in which they connected. The node itself gets its
                // name, so that every node names the same ones.
                let own = PeerInfo {
                    name: n.name.clone(),
                    ..w.own.clone()
                };
                known.push((&n.name, w.peers.iter().cloned().chain([own]).collect()));
            }
        }
    }
    // The free memory and the number of threads are those of the moment.
    let of_all = |o: &OsInfo| OsInfo {
        memory_free: 0,
        num_goroutine: 0,
        ..o.clone()
    };
    for (name, o) in os.iter().skip(1) {
        if of_all(o) != of_all(&os[0].1) {
            wrong.push(format!(
                "{} of {} is {:?}, that of {name} {o:?}",
                METHODS[0], os[0].0, os[0].1
            ));
        }
    }
    for (name, peers) in known.iter().skip(1) {
        if *peers != known[0].1 {
            wrong.push(format!(
                "{}: {} knows {:?}, {name} knows {peers:?}",
                METHODS[2], known[0].0, known[0].1
            ));
        }
    }
    wrong
}

impl MixedCluster {
    /// Compares the three `stats` answers of the nodes in `indices`.
    pub async fn compare_stats(&mut self, phase: &str, indices: &[usize]) -> Result<()> {
        let mut programs: BTreeMap<bool, String> = BTreeMap::new();
        let mut nodes = Vec::new();
        for &i in indices {
            let n = &self.nodes[i];
            let mut texts = Vec::new();
            for method in METHODS {
                let body = ask(method, json!([])).request(1).to_string();
                texts.push(n.rpc.post_raw_body(&body).await?);
            }
            let is_go = n.kind == NodeImpl::Go;
            let program = match programs.get(&is_go) {
                Some(p) => p.clone(),
                None => {
                    let out = std::process::Command::new(&n.binary)
                        .arg("version")
                        .output()?;
                    let text = String::from_utf8_lossy(&out.stdout).trim_end().to_owned();
                    programs.entry(is_go).or_insert(text).clone()
                }
            };
            nodes.push(Answers {
                name: n.name.clone(),
                program,
                texts: texts.try_into().expect("three answers"),
            });
        }
        for w in wrong_stats(&nodes) {
            self.record_finding("HIGH", phase, "stats answers differ", w);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NAMES: [&str; 3] = ["go1", "go2", "rs1"];

    /// The right answers of three nodes.
    fn right() -> Vec<Answers> {
        let peer = |i: usize, name: &str| {
            format!(r#"{{"publicKey":"key{i}","ip":"127.0.0.1","name":"{name}"}}"#)
        };
        let reply = |result: String| {
            let text = format!(r#"{{"jsonrpc":"2.0","id":1,"result":{result}}}"#) + "\n";
            (200, text)
        };
        (0..3)
            .map(|i| {
                let others: Vec<_> = (0..3)
                    .map(|k| (i + k) % 3)
                    .filter(|&k| k != i)
                    .map(|k| peer(k, NAMES[k]))
                    .collect();
                let os = format!(
                    r#"{{"os":"darwin","platform":"darwin","platformFamily":"Standalone","platformVersion":"26.5","kernelVersion":"25.5.0","memoryTotal":100,"memoryFree":{},"numCPU":18,"numGoroutine":{}}}"#,
                    i + 5,
                    i + 90
                );
                let network = format!(
                    r#"{{"numPeers":2,"peers":[{}],"self":{}}}"#,
                    others.join(","),
                    peer(i, "*self*")
                );
                Answers {
                    name: NAMES[i].to_owned(),
                    program: format!("znnd version {} (commit c{})", i / 2, i / 2),
                    texts: [
                        reply(os),
                        reply(format!(r#"{{"version":"{0}","commit":"c{0}"}}"#, i / 2)),
                        reply(network),
                    ],
                }
            })
            .collect()
    }

    /// The findings when rs1 answers `to` where it should answer `from`.
    fn with(method: usize, from: &str, to: &str) -> Vec<String> {
        let mut nodes = right();
        let text = &mut nodes[2].texts[method].1;
        assert!(text.contains(from), "{from} in {text}");
        *text = text.replacen(from, to, 1);
        wrong_stats(&nodes)
    }

    #[test]
    fn right_answers_are_no_finding() {
        assert_eq!(wrong_stats(&right()), [""; 0]);
    }

    #[test]
    fn every_wrong_answer_is_a_finding() {
        let cases = [
            // Types.
            (0, r#""memoryFree":7"#, r#""memoryFree":"7""#),
            (0, r#""numGoroutine":92"#, r#""numGoroutine":-1"#),
            (0, r#""numGoroutine":92"#, r#""numGoroutine":null"#),
            (0, r#""memoryFree":7"#, r#""memoryFree":7.5"#),
            (1, r#""commit":"c1""#, r#""commit":1"#),
            (2, r#""numPeers":2"#, r#""numPeers":"2""#),
            // Values.
            (0, r#""memoryFree":7"#, r#""memoryFree":0"#),
            (0, r#""memoryFree":7"#, r#""memoryFree":101"#),
            (0, r#""numCPU":18"#, r#""numCPU":17"#),
            (0, r#""kernelVersion":"25.5.0""#, r#""kernelVersion":"""#),
            (1, r#""version":"1""#, r#""version":"0""#),
            (1, r#""version":"1""#, r#""version":"""#),
            (1, r#""commit":"c1""#, r#""commit":"unknown""#),
            (2, r#""numPeers":2"#, r#""numPeers":3"#),
            (2, "*self*", "rs1"),
            (2, "key0", "key9"),
            // Names, order, and what does not belong there.
            (0, r#""numCPU""#, r#""numCpu""#),
            (0, r#""os":"darwin","#, ""),
            (
                0,
                r#""os":"darwin","platform":"darwin""#,
                r#""platform":"darwin","os":"darwin""#,
            ),
            (1, r#""version":"1","#, r#""version":"1", "#),
            (1, r#""commit":"c1""#, r#""commit":"c1","name":"x""#),
            (0, r#""id":1"#, r#""id":2"#),
            (0, "\n", ""),
        ];
        for (method, from, to) in cases {
            assert!(!with(method, from, to).is_empty(), "{to}");
        }
        let mut nodes = right();
        nodes[2].texts[1].0 = 500;
        assert_eq!(wrong_stats(&nodes).len(), 1);
    }

    #[test]
    fn a_peer_that_is_there_twice_is_a_finding() {
        let one = r#"{"publicKey":"key0","ip":"127.0.0.1","name":"go1"}"#;
        let twice = format!("{one},{one}");
        let mut nodes = right();
        let text = &mut nodes[2].texts[2].1;
        *text = text
            .replacen(one, &twice, 1)
            .replacen(r#""numPeers":2"#, r#""numPeers":3"#, 1);
        let wrong = wrong_stats(&nodes);
        assert_eq!(wrong.len(), 1, "{wrong:?}");
        assert!(wrong[0].contains("is there twice"));
    }
}
