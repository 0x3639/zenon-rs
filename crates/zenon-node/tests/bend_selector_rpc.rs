//! Live differential parity between the formal Bend 2.0.40 `selector_rpc` model
//! (`test/bend/selector_rpc/{selector_rpc,trace}.bend`, Suite #11, `QRpc` queries) and the real
//! `zenon-node` JSON-RPC 2.0 batch handling:
//!
//! - the batch item cap (`MAX_BATCH_REQUESTS = 1000`): a batch of more than 1000 elements is
//!   answered with one `-32600` "batch exceeds maximum of 1000 calls" error and nothing
//!   executes; exactly 1000 elements execute;
//! - the response budget (`MAX_BATCH_RESPONSE_BYTES = 25_000_000`): the length of the reply
//!   counts, brackets and commas included; reaching the budget exactly keeps executing; the
//!   answer that would first cross it (strictly `>`) is replaced by `-32003`, every later element
//!   is answered `-32003` WITHOUT being executed, and later notifications are neither executed
//!   nor answered;
//! - the empty batch (`-32600` "empty batch request").
//!
//! The rules are those of go-zenon-v1 (`internal/rpc/batch.go`).
//!
//! Both server-side batch paths run against the real [`Server`] with the real constants (no test
//! seam lowers the budget): the HTTP path (`Server::serve_single_request_bytes`, the body
//! handler behind `serve_http`) and the persistent-connection path (`Server::serve_codec` over a
//! [`StreamCodec`], the codec behind WebSocket and IPC). A registered `bend.blob` method returns
//! a result of exactly the requested size and counts every execution, so the trace
//! compares answers AND executed calls. Bend runs natively or in the pinned Docker image
//! (`BEND_MODE=auto|native|docker`); a missing Bend makes the tests fail, never skip.

#![forbid(unsafe_code)]

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, WriteHalf};
use tokio::sync::mpsc;
use zenon_common::cancel::CancellationToken;
use zenon_common::rand::WyRand;
use zenon_node::rpc::server::{
    decode_arg, decode_params, CodecOption, RpcContext, RpcService, Server, ServiceBuilder,
    StreamCodec, BATCH_RESPONSE_TOO_LARGE_CODE, INVALID_REQUEST_CODE, MAX_BATCH_REQUESTS,
    MAX_BATCH_RESPONSE_BYTES,
};

const SELECTOR_RPC_BEND_HEADER: &str = "\
import Base
import ./selector_rpc/selector_rpc.bend as M
import ./selector_rpc/trace.bend as T

def main() -> IO(Unit):
  do IO<Unit>:
";

/// Queries per generated Bend program.
const QUERIES_PER_PROGRAM: usize = 16;

// =============================================================================
// Bend 2.0.40 Live Runner (`BEND_MODE=auto|native|docker`)
// =============================================================================

fn bend_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("test/bend")
        .canonicalize()
        .expect("test/bend directory exists")
}

fn resolve_native_bend() -> Option<PathBuf> {
    let candidates = [
        env::var("BEND_BIN")
            .ok()
            .filter(|s| !s.is_empty())
            .map(PathBuf::from),
        env::var("BEND_HOME")
            .ok()
            .map(|h| PathBuf::from(h).join("bin/bend")),
        env::var("HOME")
            .ok()
            .map(|h| PathBuf::from(h).join(".bend/bin/bend")),
    ];
    candidates.into_iter().flatten().find(|p| p.is_file())
}

fn docker_image_exists(image: &str) -> bool {
    Command::new("docker")
        .args(["image", "inspect", image])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn resolve_docker_bend_image() -> String {
    if let Ok(explicit) = env::var("BEND_IMAGE") {
        if !explicit.is_empty() {
            assert!(
                docker_image_exists(&explicit),
                "BEND_IMAGE={explicit} not present in local Docker cache"
            );
            return explicit;
        }
    }
    for candidate in ["zenon-rs-bend:2.0.40", "go-zenon-bend:2.0.40"] {
        if docker_image_exists(candidate) {
            return candidate.to_string();
        }
    }
    panic!(
        "Bend 2.0.40 unavailable: install native bend or local Docker image zenon-rs-bend:2.0.40"
    );
}

/// A per-run Bend directory under `BEND_SCRATCH` (default: the gitignored `test/bend/.scratch`,
/// like `crates/zenon-node/tests/bend_laws.rs`), so a Docker daemon that only shares the
/// workspace (e.g. Colima on macOS) can mount it in `BEND_MODE=docker`; removed on drop.
struct BendScratch(PathBuf);

impl BendScratch {
    fn new(name: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let base = env::var("BEND_SCRATCH")
            .ok()
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| bend_dir().join(".scratch"));
        fs::create_dir_all(&base).expect("create BEND_SCRATCH");
        let dir = base.join(format!(
            "{name}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        if dir.exists() {
            fs::remove_dir_all(&dir).expect("clear stale bend scratch dir");
        }
        fs::create_dir_all(&dir).expect("create bend scratch dir");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for BendScratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn run_bend_queries(name: &str, query_exprs: &[String]) -> Vec<String> {
    let here = bend_dir();
    let scratch = BendScratch::new(&format!("zenon_node_bend_selector_rpc_{name}"));
    let dst = scratch.path().join("selector_rpc");
    fs::create_dir_all(&dst).expect("create bend rule dir");
    for fname in ["selector_rpc.bend", "trace.bend"] {
        fs::copy(here.join("selector_rpc").join(fname), dst.join(fname)).expect("copy .bend file");
    }

    let mut program = String::from(SELECTOR_RPC_BEND_HEADER);
    for expr in query_exprs {
        program.push_str(&format!("    IO.print(T.Trace.run([{expr}]) ++ \"\\n\")\n"));
    }
    fs::write(scratch.path().join("run.bend"), &program).expect("write run.bend");

    let mode = env::var("BEND_MODE").unwrap_or_else(|_| "auto".to_string());
    let native_bin = resolve_native_bend();
    let use_native = match mode.as_str() {
        "native" => {
            assert!(
                native_bin.is_some(),
                "BEND_MODE=native requested but no native bend binary found"
            );
            true
        }
        "docker" => false,
        _ => native_bin.is_some(),
    };

    let output = if use_native {
        Command::new(native_bin.expect("native bend binary"))
            .arg("run.bend")
            .current_dir(scratch.path())
            .env("BEND_NO_TELEMETRY", "1")
            .output()
            .expect("spawn native bend")
    } else {
        let image = resolve_docker_bend_image();
        let mount = format!("{}:/work", scratch.path().display());
        Command::new("docker")
            .args([
                "run",
                "--rm",
                "--network",
                "none",
                "-v",
                &mount,
                "-w",
                "/work",
                "-e",
                "BEND_NO_TELEMETRY=1",
                &image,
                "run.bend",
            ])
            .output()
            .expect("spawn docker bend")
    };

    assert!(
        output.status.success(),
        "bend {name} failed (status {:?})\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );

    let stdout = String::from_utf8(output.stdout).expect("bend stdout utf-8");
    let lines: Vec<String> = stdout
        .lines()
        .map(|l| l.trim_end_matches('\r').to_string())
        .filter(|l| !l.is_empty())
        .collect();
    assert_eq!(
        lines.len(),
        query_exprs.len(),
        "bend {name} line count mismatch\nstdout:\n{stdout}"
    );
    lines
}

/// One differential query: the Bend `QRpc` expression, the transport, and the Rust line.
struct Q {
    bend: String,
    transport: &'static str,
    rust: String,
}

fn assert_traces_match(suite: &str, queries: &[Q]) {
    assert!(!queries.is_empty(), "[{suite}] no queries");
    for (chunk_index, chunk) in queries.chunks(QUERIES_PER_PROGRAM).enumerate() {
        let exprs: Vec<String> = chunk.iter().map(|q| q.bend.clone()).collect();
        let bend_lines = run_bend_queries(&format!("{suite}_{chunk_index}"), &exprs);
        for (i, (q, bend_line)) in chunk.iter().zip(bend_lines.iter()).enumerate() {
            let n = chunk_index * QUERIES_PER_PROGRAM + i;
            assert_eq!(
                &q.rust, bend_line,
                "[{suite}] {} mismatch at query #{n}\n  rust : {}\n  bend : {bend_line}",
                q.transport, q.rust
            );
        }
    }
}

// =============================================================================
// Batch Elements & Their Bend `RpcItem`s
// =============================================================================

/// One batch element, mirroring `selector_rpc.bend`'s `RpcItem`.
#[derive(Clone, Copy, Debug)]
enum Item {
    /// A `bend.blob` call whose result has exactly `size` bytes.
    Call { id: u64, size: u64 },
    /// A `bend.blob` notification (executed, never answered).
    Notif,
    /// A message with a valid id but no method (answered `-32600` with its id).
    InvalidId { id: u64 },
    /// An element with neither a valid id nor a call shape (answered `-32600`, id `null`);
    /// `shape` picks one of three such encodings. Shape 1, an object without an id, must not
    /// follow the crossing of the budget: go-zenon-v1 then skips it like a notification, which
    /// the model leaves out (see `RInvalid` in `selector_rpc.bend`).
    Invalid { shape: u8 },
}

/// The length of the answer to a `bend.blob` call.
fn ok_len(id: u64, size: u64) -> u64 {
    format!(r#"{{"jsonrpc":"2.0","id":{id},"result":}}"#).len() as u64 + size
}

/// The length of the `-32600` answer to an invalid element.
fn invalid_len(item: &Item) -> u64 {
    let (id, message) = match *item {
        Item::InvalidId { id } => (id.to_string(), "missing method"),
        Item::Invalid { shape } => {
            let message = match shape % 3 {
                0 => "invalid request id",
                1 => "missing method",
                _ => "invalid batch element",
            };
            ("null".to_string(), message)
        }
        _ => panic!("{item:?} is valid"),
    };
    let answer =
        format!(r#"{{"jsonrpc":"2.0","id":{id},"error":{{"code":-32600,"message":"{message}"}}}}"#);
    answer.len() as u64
}

fn item_json(item: &Item) -> String {
    match *item {
        Item::Call { id, size } => {
            format!(r#"{{"jsonrpc":"2.0","id":{id},"method":"bend.blob","params":[{size}]}}"#)
        }
        Item::Notif => r#"{"jsonrpc":"2.0","method":"bend.blob","params":[3]}"#.to_string(),
        Item::InvalidId { id } => format!(r#"{{"jsonrpc":"2.0","id":{id}}}"#),
        Item::Invalid { shape } => match shape % 3 {
            0 => r#"{"jsonrpc":"2.0","id":[1],"method":"bend.blob","params":[1]}"#.to_string(),
            1 => r#"{"jsonrpc":"2.0"}"#.to_string(),
            _ => "7".to_string(),
        },
    }
}

fn item_bend(item: &Item) -> String {
    match *item {
        Item::Call { id, size } => format!("M.RCall{{{id}n, {}n}}", ok_len(id, size)),
        Item::Notif => "M.RNotif{}".to_string(),
        Item::InvalidId { id } => format!("M.RInvalidId{{{id}n, {}n}}", invalid_len(item)),
        Item::Invalid { .. } => format!("M.RInvalid{{{}n}}", invalid_len(item)),
    }
}

fn batch_body(items: &[Item]) -> String {
    let parts: Vec<String> = items.iter().map(item_json).collect();
    format!("[{}]", parts.join(","))
}

fn bend_query(items: &[Item]) -> String {
    let parts: Vec<String> = items.iter().map(item_bend).collect();
    format!(
        "T.QRpc{{{}n, [{}]}}",
        MAX_BATCH_RESPONSE_BYTES,
        parts.join(", ")
    )
}

// =============================================================================
// Real Server Harness (HTTP body path + persistent StreamCodec path)
// =============================================================================

/// `bend.blob(n)`: returns a result whose JSON encoding is exactly `n` bytes and counts every
/// execution (calls and notifications alike).
struct BlobService {
    executed: Arc<AtomicUsize>,
}

fn blob(n: u64) -> Value {
    assert!(n >= 1, "a result has at least one byte");
    if n == 1 {
        Value::from(7)
    } else {
        Value::String("x".repeat((n - 2) as usize))
    }
}

impl RpcService for BlobService {
    fn register(&self, builder: &mut ServiceBuilder) {
        let executed = Arc::clone(&self.executed);
        builder.method_inline("blob", move |_ctx, params| {
            executed.fetch_add(1, Ordering::SeqCst);
            let args = decode_params(&params, 1, 1)?;
            let n: u64 = decode_arg(&args, 0)?;
            Ok(blob(n))
        });
    }
}

struct StreamConn {
    writer: WriteHalf<DuplexStream>,
    lines: mpsc::UnboundedReceiver<String>,
}

struct Harness {
    server: Arc<Server>,
    executed: Arc<AtomicUsize>,
    stream: StreamConn,
}

impl Harness {
    async fn start() -> Self {
        let server = Server::new();
        let executed = Arc::new(AtomicUsize::new(0));
        server
            .register_name(
                "bend",
                &BlobService {
                    executed: Arc::clone(&executed),
                },
            )
            .expect("register bend service");

        let (client_side, server_side) = tokio::io::duplex(1 << 20);
        let (server_read, server_write) = tokio::io::split(server_side);
        let codec = StreamCodec::new(server_read, server_write, "bend-selector-rpc");
        let srv = Arc::clone(&server);
        tokio::spawn(async move { srv.serve_codec(codec, CodecOption(0)).await });

        let (client_read, client_write) = tokio::io::split(client_side);
        let (tx, rx) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            let mut reader = BufReader::new(client_read);
            loop {
                let mut line = String::new();
                match reader.read_line(&mut line).await {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        if tx.send(line.trim_end().to_string()).is_err() {
                            break;
                        }
                    }
                }
            }
        });

        Self {
            server,
            executed,
            stream: StreamConn {
                writer: client_write,
                lines: rx,
            },
        }
    }

    fn executed(&self) -> usize {
        self.executed.load(Ordering::SeqCst)
    }

    /// The HTTP request-body path: `Server::serve_single_request_bytes`.
    async fn http(&self, body: &str) -> (Option<String>, usize) {
        let before = self.executed();
        let reply = self
            .server
            .serve_single_request_bytes(RpcContext::new(CancellationToken::new()), body.as_bytes())
            .await
            .map(|b| {
                String::from_utf8(b)
                    .expect("utf-8 reply")
                    .trim_end()
                    .to_string()
            });
        (reply, self.executed() - before)
    }

    /// The persistent-connection path: one newline-delimited reply per answered batch.
    async fn stream(&mut self, body: &str) -> (Option<String>, usize) {
        let before = self.executed();
        self.stream
            .writer
            .write_all(format!("{body}\n").as_bytes())
            .await
            .expect("write batch");
        self.stream.writer.flush().await.expect("flush batch");
        let line = tokio::time::timeout(Duration::from_secs(120), self.stream.lines.recv())
            .await
            .expect("stream reply within 120s")
            .expect("stream open");
        (Some(line), self.executed() - before)
    }
}

/// `Trace.rpc` for a real reply: the whole-batch rejections, or the answers plus executions.
fn rpc_line(reply: Option<String>, executed: usize) -> String {
    let Some(reply) = reply else {
        return format!("rpc answers - exec {executed}");
    };
    let v: Value = serde_json::from_str(&reply).expect("reply is JSON");
    match v {
        Value::Object(_) => {
            assert_eq!(executed, 0, "a whole-batch rejection executes nothing");
            assert_eq!(v["id"], Value::Null, "whole-batch rejection id");
            assert_eq!(v["error"]["code"], Value::from(INVALID_REQUEST_CODE));
            match v["error"]["message"].as_str() {
                Some("batch exceeds maximum of 1000 calls") => "rpc reject_too_large".to_string(),
                Some("empty batch request") => "rpc reject_empty".to_string(),
                other => panic!("unexpected single-object reply {other:?}: {reply}"),
            }
        }
        Value::Array(answers) => {
            let mut out = Vec::with_capacity(answers.len());
            for a in &answers {
                let id = match &a["id"] {
                    Value::Null => "null".to_string(),
                    Value::Number(n) => n.to_string(),
                    other => panic!("unexpected answer id {other}"),
                };
                if a.get("result").is_some() {
                    assert!(a.get("error").is_none());
                    out.push(format!("ok:{id}"));
                } else {
                    let code = a["error"]["code"].as_i64().expect("error code");
                    out.push(format!("err:{id}:{code}"));
                }
            }
            let answers = if out.is_empty() {
                "-".to_string()
            } else {
                out.join(",")
            };
            format!("rpc answers {answers} exec {executed}")
        }
        other => panic!("unexpected reply shape {other}"),
    }
}

/// Runs `items` through both transports (the stream path only when the batch yields a reply)
/// and records one query per transport.
async fn run(h: &mut Harness, qs: &mut Vec<Q>, items: &[Item]) -> String {
    let body = batch_body(items);
    let bend = bend_query(items);
    let (reply, executed) = h.http(&body).await;
    let http_line = rpc_line(reply, executed);
    let answered = items.len() > MAX_BATCH_REQUESTS
        || items.is_empty()
        || items.iter().any(|i| !matches!(i, Item::Notif));
    if answered {
        let (reply, executed) = h.stream(&body).await;
        let stream_line = rpc_line(reply, executed);
        assert_eq!(stream_line, http_line, "HTTP and stream paths diverged");
        qs.push(Q {
            bend: bend.clone(),
            transport: "stream",
            rust: stream_line,
        });
    }
    qs.push(Q {
        bend,
        transport: "http",
        rust: http_line.clone(),
    });
    http_line
}

fn call(id: u64, size: u64) -> Item {
    Item::Call { id, size }
}

/// A call whose whole answer is `len` bytes long.
fn call_of_len(id: u64, len: u64) -> Item {
    call(id, len - ok_len(id, 0))
}

const MAX: u64 = MAX_BATCH_RESPONSE_BYTES as u64;

/// The longest answer that fits the budget alone: what the brackets leave of it.
const MAX_ANSWER: u64 = MAX - 2;

// =============================================================================
// R1: Batch Item Cap (1000 vs 1001) & Empty Batch
// =============================================================================

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bend_selector_rpc_r1_batch_item_cap_and_empty_batch() {
    assert_eq!(MAX_BATCH_REQUESTS, 1000, "go-zenon-v1 MaxBatchCalls");
    let mut h = Harness::start().await;
    let mut qs = Vec::new();

    let calls = |n: u64| (1..=n).map(|i| call(i, 1 + i % 7)).collect::<Vec<_>>();
    let line = run(&mut h, &mut qs, &calls(1000)).await;
    assert!(
        line.ends_with("exec 1000"),
        "1000 calls all execute: {line}"
    );
    let line = run(&mut h, &mut qs, &calls(1001)).await;
    assert_eq!(line, "rpc reject_too_large", "1001 calls");

    let notifs = vec![Item::Notif; 1000];
    let line = run(&mut h, &mut qs, &notifs).await;
    assert_eq!(line, "rpc answers - exec 1000");
    let notifs = vec![Item::Notif; 1001];
    assert_eq!(run(&mut h, &mut qs, &notifs).await, "rpc reject_too_large");

    let mut mixed: Vec<Item> = Vec::new();
    for i in 0..1000u64 {
        mixed.push(match i % 4 {
            0 => call(i + 1, 2),
            1 => Item::Notif,
            2 => Item::InvalidId { id: i + 1 },
            _ => Item::Invalid { shape: i as u8 },
        });
    }
    run(&mut h, &mut qs, &mixed).await;
    mixed.push(call(5_000, 1));
    assert_eq!(run(&mut h, &mut qs, &mixed).await, "rpc reject_too_large");

    assert_eq!(run(&mut h, &mut qs, &[]).await, "rpc reject_empty");
    run(&mut h, &mut qs, &[call(1, 1)]).await;
    run(
        &mut h,
        &mut qs,
        &[
            Item::Invalid { shape: 0 },
            Item::Invalid { shape: 1 },
            Item::Invalid { shape: 2 },
            Item::InvalidId { id: 9 },
        ],
    )
    .await;

    assert_traces_match("r1", &qs);
}

// =============================================================================
// R2: 25 MB Response Budget (exact boundary, strict crossing, post-overflow answers)
// =============================================================================

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bend_selector_rpc_r2_response_budget_boundary_and_post_overflow() {
    assert_eq!(MAX, 25_000_000, "go-zenon-v1 MaxBatchResponseBytes");
    assert_eq!(BATCH_RESPONSE_TOO_LARGE_CODE, -32003);
    assert_eq!(INVALID_REQUEST_CODE, -32600);
    let mut h = Harness::start().await;
    let mut qs = Vec::new();
    let half = MAX / 2;

    // Exactly at the budget, with one comma: every element executes and is answered.
    let line = run(
        &mut h,
        &mut qs,
        &[
            call_of_len(1, half),
            Item::Notif,
            call_of_len(2, MAX_ANSWER - half - 1),
            Item::Notif,
        ],
    )
    .await;
    assert_eq!(
        line, "rpc answers ok:1,ok:2 exec 4",
        "answers that fill the budget exactly"
    );

    // One byte over: the crossing call executed, but its answer and those to all later
    // elements are -32003; later calls and notifications do not execute.
    let line = run(
        &mut h,
        &mut qs,
        &[
            call_of_len(1, half),
            call_of_len(2, MAX_ANSWER - half),
            call(3, 5),
            Item::Notif,
            Item::InvalidId { id: 4 },
            Item::Invalid { shape: 2 },
            Item::Invalid { shape: 0 },
            call(5, 1),
            Item::Notif,
        ],
    )
    .await;
    assert_eq!(
        line,
        "rpc answers ok:1,err:2:-32003,err:3:-32003,err:4:-32003,err:null:-32003,\
         err:null:-32003,err:5:-32003 exec 2"
    );

    // The very first answer crosses the budget.
    let line = run(
        &mut h,
        &mut qs,
        &[
            call_of_len(1, MAX_ANSWER + 1),
            Item::Notif,
            call(2, 1),
            call(3, 1),
        ],
    )
    .await;
    assert_eq!(
        line,
        "rpc answers err:1:-32003,err:2:-32003,err:3:-32003 exec 1"
    );

    // A single answer that uses up the budget: the next answer crosses it.
    let line = run(
        &mut h,
        &mut qs,
        &[
            call_of_len(1, MAX_ANSWER),
            Item::Notif,
            call(2, 1),
            call(3, 1),
        ],
    )
    .await;
    assert_eq!(line, "rpc answers ok:1,err:2:-32003,err:3:-32003 exec 3");

    // Answers to invalid elements count toward the budget: reaching it exactly keeps going ...
    let invalid = Item::Invalid { shape: 1 };
    let line = run(
        &mut h,
        &mut qs,
        &[
            call_of_len(1, MAX_ANSWER - 1 - invalid_len(&invalid)),
            invalid,
            call(2, 1),
            call(3, 1),
        ],
    )
    .await;
    assert_eq!(
        line,
        "rpc answers ok:1,err:null:-32600,err:2:-32003,err:3:-32003 exec 2"
    );
    // ... and an invalid element can be the crossing one.
    let invalid = Item::InvalidId { id: 2 };
    let line = run(
        &mut h,
        &mut qs,
        &[
            call_of_len(1, MAX_ANSWER - invalid_len(&invalid)),
            invalid,
            call(3, 1),
            Item::Notif,
            Item::InvalidId { id: 4 },
        ],
    )
    .await;
    assert_eq!(
        line,
        "rpc answers ok:1,err:2:-32003,err:3:-32003,err:4:-32003 exec 1"
    );

    // Notifications never count toward the budget.
    let mut notif_heavy = vec![call_of_len(1, MAX_ANSWER)];
    notif_heavy.extend(std::iter::repeat_n(Item::Notif, 50));
    let line = run(&mut h, &mut qs, &notif_heavy).await;
    assert_eq!(line, "rpc answers ok:1 exec 51");
    notif_heavy.push(call(2, 1));
    notif_heavy.extend(std::iter::repeat_n(Item::Notif, 3));
    let line = run(&mut h, &mut qs, &notif_heavy).await;
    assert_eq!(line, "rpc answers ok:1,err:2:-32003 exec 52");

    // The case the model leaves out: past the budget, an object without an id is skipped.
    let body = batch_body(&[
        call_of_len(1, MAX_ANSWER + 1),
        Item::Invalid { shape: 1 },
        call(2, 1),
    ]);
    let (reply, executed) = h.http(&body).await;
    assert_eq!(
        rpc_line(reply, executed),
        "rpc answers err:1:-32003,err:2:-32003 exec 1"
    );

    assert_traces_match("r2", &qs);
}

// =============================================================================
// R3: Seeded Random Batches Straddling the Item Cap and the Response Budget
// =============================================================================

fn random_item(rng: &mut WyRand, id: u64, big: bool) -> Item {
    match rng.next_usize(10) {
        0..=4 => {
            let size = if big && rng.next_usize(3) == 0 {
                rng.range_u64(3_000_000, 13_000_000)
            } else {
                rng.range_u64(1, 300)
            };
            call(id, size)
        }
        5..=6 => Item::Notif,
        7 => Item::InvalidId { id },
        // An object without an id only where the budget is out of reach (see `Item::Invalid`).
        _ if big => Item::Invalid {
            shape: 2 * rng.next_usize(2) as u8,
        },
        _ => Item::Invalid {
            shape: rng.next_usize(3) as u8,
        },
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bend_selector_rpc_r3_seeded_random_batches() {
    let mut h = Harness::start().await;
    let mut qs = Vec::new();
    let mut rng = WyRand::from_seed(0x5e1e_c70e_2026_0012);
    let mut over_budget = 0usize;
    let mut rejected = 0usize;

    for round in 0..36u64 {
        let len = match round % 6 {
            0 => rng.range_u64(995, 1005),
            1 => rng.range_u64(1, 3),
            _ => rng.range_u64(4, 24),
        };
        let big = round % 6 != 0;
        let items: Vec<Item> = (0..len)
            .map(|i| random_item(&mut rng, round * 10_000 + i + 1, big))
            .collect();
        let line = run(&mut h, &mut qs, &items).await;
        if line.contains("-32003") {
            over_budget += 1;
        }
        if line == "rpc reject_too_large" {
            rejected += 1;
        }
    }
    assert!(
        over_budget >= 4,
        "random batches must cross the budget ({over_budget})"
    );
    assert!(
        rejected >= 2,
        "random batches must exceed the item cap ({rejected})"
    );

    assert_traces_match("r3", &qs);
}
